//! Forwarded application logs: ingest, storage, retention (issue #370, design doc 8, 9).
//!
//! Every service forwards its `tracing` events as `log.batch` over Core-NATS
//! (`vp.log.batch.<service>`, #368). The catalog subscribes to `vp.log.batch.>`, writes the
//! records in bundles into the `logs` table and publishes each newly stored record on the
//! [`LogBus`] (live channel, #376). A retention task prunes by age and row count according to
//! `CatalogConfig.logs`.
//!
//! **No feedback loop:** the catalog forwards its own logs through the same path, so every
//! stored batch would otherwise produce a new log record. The per-batch path (receive, store,
//! publish) therefore logs nothing below `warn`, and warnings are throttled per kind
//! ([`WarnThrottle`]).

mod retention;
mod settings;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use futures::{Stream, StreamExt};
use serde_json::{Map, Number, Value};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use vp_common::generated::{
    LogBatchV1, LogBatchV1RecordsItemFieldsValue as FieldValue, LogBatchV1RecordsItemLevel as Lvl,
};
use vp_common::nats::decode;

use crate::db::logs::{self, LogLevel, NewLog};
pub use crate::db::logs::{LogFilter, StoredLog};
use crate::db::{Readers, Writer};

pub use retention::{RetentionTiming, prune_now, spawn_retention};
pub use settings::SharedLogsSettings;

/// Core-NATS subscription of the catalog (`vp.log.batch.<service>`).
pub const SUBJECT_WILDCARD: &str = "vp.log.batch.>";
const SUBJECT_PREFIX: &str = "vp.log.batch.";

/// Target of the synthetic record that reports lost records.
pub const SELF_TARGET: &str = "vp_catalog::logs";

/// Capacity of the [`LogBus`]; a live session that falls further behind loses records and gets `logs_dropped`.
pub const BUS_CAPACITY: usize = 4096;

/// Internal broadcast of newly stored records (live channel).
#[derive(Clone)]
pub struct LogBus {
    tx: broadcast::Sender<Arc<StoredLog>>,
}

impl LogBus {
    pub fn new(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity.max(1)).0,
        }
    }

    /// Publishes to all current subscribers; having none is fine.
    pub fn publish(&self, log: StoredLog) {
        let _ = self.tx.send(Arc::new(log));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<StoredLog>> {
        self.tx.subscribe()
    }
}

impl Default for LogBus {
    fn default() -> Self {
        Self::new(BUS_CAPACITY)
    }
}

fn level_of(l: Lvl) -> LogLevel {
    match l {
        Lvl::Error => LogLevel::Error,
        Lvl::Warn => LogLevel::Warn,
        Lvl::Info => LogLevel::Info,
        Lvl::Debug => LogLevel::Debug,
        Lvl::Trace => LogLevel::Trace,
    }
}

fn millis(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Converts a received batch into records.
///
/// Returns `None` if the subject suffix does not match `batch.service`: NATS permissions
/// already restrict who may publish where, this additionally keeps a service from filing
/// records under another name. `dropped > 0` adds one synthetic WARN record so the loss is
/// visible in the UI.
pub fn records_from_batch(
    subject: &str,
    batch: LogBatchV1,
    now: DateTime<Utc>,
) -> Option<Vec<NewLog>> {
    let service = batch.service.to_string();
    if subject.strip_prefix(SUBJECT_PREFIX) != Some(service.as_str()) {
        return None;
    }
    let instance: String = batch.instance.clone().into();
    let mut out = Vec::with_capacity(batch.records.len() + 1);
    if batch.dropped > 0 {
        let mut fields = Map::new();
        fields.insert("dropped".into(), Value::from(batch.dropped));
        out.push(NewLog {
            ts: millis(now),
            service: service.clone(),
            instance: instance.clone(),
            level: LogLevel::Warn,
            target: SELF_TARGET.into(),
            message: format!("{} log records dropped by {instance}", batch.dropped),
            fields,
            video_ulid: None,
        });
    }
    for r in batch.records {
        let fields = r
            .fields
            .into_iter()
            .map(|(k, v)| {
                let v = match v {
                    FieldValue::String(s) => Value::String(s.to_string()),
                    FieldValue::Number(n) => Number::from_f64(n).map_or(Value::Null, Value::Number),
                    FieldValue::Boolean(b) => Value::Bool(b),
                };
                (k, v)
            })
            .collect();
        out.push(NewLog {
            ts: millis(r.ts),
            service: service.clone(),
            instance: instance.clone(),
            level: level_of(r.level),
            target: r.target.to_string(),
            message: r.message.to_string(),
            fields,
            video_ulid: r.video_id.map(|v| v.to_string()),
        });
    }
    Some(out)
}

/// At most one warning per kind and interval; the next one carries the suppressed count.
#[derive(Debug)]
pub struct WarnThrottle {
    interval: Duration,
    state: HashMap<&'static str, (Option<Instant>, u64)>,
}

impl WarnThrottle {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            state: HashMap::new(),
        }
    }

    /// Counts `n` events of `kind`. Returns the number of events to report (including
    /// those suppressed since the last report) if a warning is due now.
    pub fn hit(&mut self, kind: &'static str, n: u64, now: Instant) -> Option<u64> {
        let (last, count) = self.state.entry(kind).or_insert((None, 0));
        *count += n;
        if last.is_some_and(|t| now.duration_since(t) < self.interval) {
            return None;
        }
        *last = Some(now);
        Some(std::mem::take(count))
    }
}

/// Tuning of the ingest loop (defaults are the production values).
#[derive(Debug, Clone, Copy)]
pub struct IngestOptions {
    /// Flush when this many records are pending.
    pub flush_count: usize,
    /// Flush at the latest this long after the first pending record arrived.
    pub flush_interval: Duration,
    /// Records beyond this many pending ones are discarded (and counted).
    pub max_pending: usize,
    /// Minimum distance between two warnings of one kind.
    pub warn_interval: Duration,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            flush_count: 2_000,
            flush_interval: Duration::from_millis(500),
            max_pending: 20_000,
            warn_interval: Duration::from_secs(60),
        }
    }
}

/// A received `log.batch` message.
#[derive(Debug, Clone)]
pub struct RawBatch {
    pub subject: String,
    pub payload: Vec<u8>,
}

/// Where the ingest loop writes to.
#[derive(Clone)]
pub struct Sink {
    pub writer: Writer,
    pub readers: Arc<Readers>,
    pub bus: LogBus,
    /// Records stored since the start; the retention task reads it for its burst guard.
    pub inserted: Arc<AtomicU64>,
}

/// Collects records until a flush is due.
#[derive(Debug, Default)]
struct Pending {
    rows: Vec<NewLog>,
    since: Option<Instant>,
}

impl Pending {
    /// Takes as many records as fit below `max`; returns how many were discarded.
    fn push(&mut self, rows: Vec<NewLog>, max: usize, now: Instant) -> usize {
        let room = max.saturating_sub(self.rows.len());
        let dropped = rows.len().saturating_sub(room);
        self.rows.extend(rows.into_iter().take(room));
        if !self.rows.is_empty() && self.since.is_none() {
            self.since = Some(now);
        }
        dropped
    }
}

/// Stores `rows` in one transaction. Hands the rows back so a failed flush can be retried.
fn store(
    conn: &mut rusqlite::Connection,
    received: &str,
    rows: Vec<NewLog>,
) -> (Vec<NewLog>, crate::db::Result<Vec<i64>>) {
    let result = (|| {
        let tx = conn.transaction()?;
        let ids = logs::insert_batch(&tx, received, &rows)?;
        tx.commit()?;
        Ok(ids)
    })();
    (rows, result)
}

/// Writes the pending records, then publishes them on the bus. On a failed write the records
/// stay pending (and are retried at the next flush).
async fn flush(sink: &Sink, pending: &mut Pending, throttle: &mut WarnThrottle) {
    if pending.rows.is_empty() {
        return;
    }
    let rows = std::mem::take(&mut pending.rows);
    let received = crate::db::now_rfc3339();
    let stored = sink
        .writer
        .call(move |conn| Ok(store(conn, &received, rows)))
        .await;
    let (rows, ids) = match stored {
        Ok((rows, Ok(ids))) => (rows, ids),
        Ok((rows, Err(e))) => {
            pending.rows = rows;
            // Restart the interval; otherwise `since` stays in the past and the ingest loop
            // would retry in a tight loop for as long as the store keeps failing.
            pending.since = Some(Instant::now());
            warn_throttled(throttle, "store_failed", 1, || {
                format!("cannot store log records, will retry: {e}")
            });
            return;
        }
        Err(e) => {
            // The writer is gone (shutdown); nothing can be stored any more.
            warn_throttled(throttle, "writer_stopped", 1, || {
                format!("log records discarded: {e}")
            });
            pending.since = None;
            return;
        }
    };
    pending.since = None;
    sink.inserted.fetch_add(ids.len() as u64, Ordering::Relaxed);
    let mut ulids: Vec<String> = rows.iter().filter_map(|r| r.video_ulid.clone()).collect();
    ulids.sort_unstable();
    ulids.dedup();
    let video_ids = if ulids.is_empty() {
        HashMap::new()
    } else {
        match sink
            .readers
            .read(move |conn| logs::video_ids_for(conn, &ulids))
            .await
        {
            Ok(m) => m,
            Err(e) => {
                warn_throttled(throttle, "video_lookup_failed", 1, || {
                    format!("cannot resolve video ids of log records: {e}")
                });
                HashMap::new()
            }
        }
    };
    for (id, row) in ids.into_iter().zip(rows) {
        let video_id = row
            .video_ulid
            .as_ref()
            .and_then(|u| video_ids.get(u))
            .copied();
        sink.bus.publish(StoredLog::new(id, row, video_id));
    }
}

fn warn_throttled(
    throttle: &mut WarnThrottle,
    kind: &'static str,
    n: u64,
    message: impl FnOnce() -> String,
) {
    if let Some(count) = throttle.hit(kind, n, Instant::now()) {
        tracing::warn!(kind, count, "{}", message());
    }
}

/// Processes `input` until it ends or `shutdown` is triggered, then flushes the rest once.
pub async fn ingest<S>(
    mut input: S,
    sink: Sink,
    options: IngestOptions,
    shutdown: CancellationToken,
) where
    S: Stream<Item = RawBatch> + Unpin,
{
    let mut pending = Pending::default();
    let mut throttle = WarnThrottle::new(options.warn_interval);
    loop {
        let due = pending.since.map(|t| t + options.flush_interval);
        tokio::select! {
            () = shutdown.cancelled() => break,
            () = async {
                match due {
                    Some(t) => tokio::time::sleep_until(tokio::time::Instant::from_std(t)).await,
                    None => std::future::pending().await,
                }
            } => flush(&sink, &mut pending, &mut throttle).await,
            msg = input.next() => {
                let Some(msg) = msg else { break };
                let rows = match decode::<LogBatchV1>(&msg.payload) {
                    Ok(m) => records_from_batch(&msg.subject, m.payload, Utc::now()),
                    Err(_) => {
                        warn_throttled(&mut throttle, "malformed", 1, || {
                            "ignoring malformed log batch".into()
                        });
                        continue;
                    }
                };
                let Some(rows) = rows else {
                    warn_throttled(&mut throttle, "subject_mismatch", 1, || {
                        "ignoring log batch whose subject does not match its service".into()
                    });
                    continue;
                };
                let dropped = pending.push(rows, options.max_pending, Instant::now());
                if dropped > 0 {
                    warn_throttled(&mut throttle, "overflow", dropped as u64, || {
                        "log records discarded, ingest buffer full".into()
                    });
                }
                if pending.rows.len() >= options.flush_count {
                    flush(&sink, &mut pending, &mut throttle).await;
                }
            }
        }
    }
    flush(&sink, &mut pending, &mut throttle).await;
}

/// Subscribes to `vp.log.batch.>` and stores everything until `shutdown`.
pub async fn run(
    client: async_nats::Client,
    sink: Sink,
    shutdown: CancellationToken,
) -> Result<(), async_nats::SubscribeError> {
    let sub = client.subscribe(SUBJECT_WILDCARD).await?;
    let input = sub.map(|m| RawBatch {
        subject: m.subject.to_string(),
        payload: m.payload.to_vec(),
    });
    ingest(Box::pin(input), sink, IngestOptions::default(), shutdown).await;
    Ok(())
}

#[cfg(test)]
mod tests;
