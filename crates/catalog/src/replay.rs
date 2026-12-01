//! `vp-catalog replay`: rebuilds an empty `catalog.db` from the JetStream stream `VP_EVENTS`
//! (Design-Doc 8.1, `docs/backup.md`).
//!
//! The run uses its own short-lived consumer `catalog-replay` (all events from sequence 1) and
//! the same projection as the live consumer. The operational consumer `catalog-all` keeps its
//! position and later re-delivers events that are already stored; the projection drops them as
//! duplicates (event ID).

use std::time::{Duration, Instant};

use async_nats::jetstream::{self, AckKind, consumer::DeliverPolicy};
use futures::StreamExt;
use rusqlite::Connection;
use vp_common::generated::Envelope;
use vp_common::nats::{ConsumerSpec, get_or_create_consumer};

use crate::db::{DbError, Writer};
use crate::naming::Naming;
use crate::projection::consumer::STREAM;
use crate::projection::{Outcome, apply_described};

/// Name of the one-off consumer; the only extra consumer the catalog may create (NATS ACL).
pub const CONSUMER: &str = "catalog-replay";
/// A consumer left behind by an aborted run expires after this time.
const INACTIVE_THRESHOLD: Duration = Duration::from_secs(10 * 60);
const FETCH_EXPIRES: Duration = Duration::from_secs(5);
const PROGRESS_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error(
        "replay needs an empty database ({0} events stored); use `rebuild` for an existing one"
    )]
    NotEmpty(i64),
    #[error(
        "history incomplete: stream {STREAM} starts at sequence {0}; use --allow-partial to replay what is left"
    )]
    Partial(u64),
    #[error("NATS: {0}")]
    Nats(String),
    /// Names the event ID and stream sequence; the transaction of the batch was rolled back.
    #[error("{0}")]
    Projection(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

fn nats(e: impl std::fmt::Display) -> ReplayError {
    ReplayError::Nats(e.to_string())
}

#[derive(Debug, Clone, Copy)]
pub struct ReplayOptions {
    pub allow_partial: bool,
    pub batch: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplayStats {
    pub events: u64,
    pub duplicates: u64,
    /// Messages that were not a valid envelope (terminated, as in live operation).
    pub invalid: u64,
    pub videos: i64,
    pub first_seq: u64,
    pub last_seq: u64,
}

/// Fails unless the `events` table is empty.
pub fn ensure_empty(conn: &Connection) -> Result<(), ReplayError> {
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .map_err(DbError::from)?;
    if n == 0 {
        Ok(())
    } else {
        Err(ReplayError::NotEmpty(n))
    }
}

/// The stream dropped old events (`max_bytes`) when it no longer starts at sequence 1.
pub fn check_history(
    messages: u64,
    first_seq: u64,
    allow_partial: bool,
) -> Result<bool, ReplayError> {
    let partial = messages > 0 && first_seq > 1;
    if partial && !allow_partial {
        return Err(ReplayError::Partial(first_seq));
    }
    Ok(partial)
}

/// The run is finished once the sequence seen at the start was processed, or the consumer
/// has nothing left (`num_pending == 0`, nothing awaiting an ack) after an empty fetch.
pub fn is_done(last_processed: u64, target_last: u64, pending: u64, ack_pending: usize) -> bool {
    last_processed >= target_last || (pending == 0 && ack_pending == 0)
}

fn spec(batch: usize) -> ConsumerSpec {
    ConsumerSpec {
        stream: STREAM.into(),
        name: CONSUMER.into(),
        filter_subject: "vp.>".into(),
        ack_wait: Duration::from_secs(60),
        max_deliver: -1,
        backoff: Vec::new(),
        max_ack_pending: batch as i64,
        inactive_threshold: Some(INACTIVE_THRESHOLD),
        deliver_policy: DeliverPolicy::All,
    }
}

/// Projects one batch inside the caller's transaction. Returns (stored, duplicates). The first
/// failing event aborts the batch (the caller rolls back) and is named in the error.
pub fn project_batch(
    tx: &Connection,
    items: &[(u64, Envelope)],
    naming: &Naming,
) -> Result<(u64, u64), DbError> {
    let (mut stored, mut dups) = (0, 0);
    for (seq, env) in items {
        match apply_described(tx, env, naming) {
            Ok((Outcome::Stored, _)) => stored += 1,
            Ok((Outcome::Duplicate, _)) => dups += 1,
            Err(crate::projection::ProjectionError::Db(d)) => return Err(d),
            Err(e) => {
                return Err(DbError::Task(format!(
                    "projection of event {} (stream sequence {seq}) failed: {e}",
                    *env.id
                )));
            }
        }
    }
    Ok((stored, dups))
}

/// Replays the whole stream into the (empty) database behind `writer`.
pub async fn run(
    js: &jetstream::Context,
    writer: &Writer,
    naming: &Naming,
    opts: ReplayOptions,
) -> Result<ReplayStats, ReplayError> {
    writer.call(|conn| Ok(ensure_empty(conn))).await??;
    let mut stream = js.get_stream(STREAM).await.map_err(nats)?;
    let info = stream.info().await.map_err(nats)?;
    let (messages, first_seq, last_seq) = (
        info.state.messages,
        info.state.first_sequence,
        info.state.last_sequence,
    );
    if check_history(messages, first_seq, opts.allow_partial)? {
        tracing::warn!(
            first_seq,
            "history incomplete, stream starts at sequence {first_seq}"
        );
    }
    let mut stats = ReplayStats {
        first_seq,
        last_seq,
        ..Default::default()
    };
    if messages == 0 {
        tracing::warn!("stream {STREAM} is empty; nothing to replay");
        return Ok(stats);
    }

    // A consumer from an aborted run would continue at its old position: start from scratch.
    match stream.delete_consumer(CONSUMER).await {
        Ok(_) => tracing::info!(consumer = CONSUMER, "removed leftover replay consumer"),
        Err(e) => tracing::debug!(error = %e, "no leftover replay consumer"),
    }
    let mut consumer = get_or_create_consumer(js, &spec(opts.batch))
        .await
        .map_err(nats)?;

    let started = Instant::now();
    let mut last_report = Instant::now();
    let mut last_processed = 0u64;
    loop {
        let mut batch = consumer
            .fetch()
            .max_messages(opts.batch)
            .expires(FETCH_EXPIRES)
            .messages()
            .await
            .map_err(nats)?;
        let mut msgs = Vec::new();
        while let Some(m) = batch.next().await {
            msgs.push(m.map_err(nats)?);
        }
        if msgs.is_empty() {
            let ci = consumer.info().await.map_err(nats)?;
            if is_done(last_processed, last_seq, ci.num_pending, ci.num_ack_pending) {
                break;
            }
            continue;
        }
        let mut items: Vec<(u64, Envelope)> = Vec::with_capacity(msgs.len());
        for m in &msgs {
            let seq = m.info().map_err(nats)?.stream_sequence;
            last_processed = last_processed.max(seq);
            match serde_json::from_slice::<Envelope>(&m.payload) {
                Ok(env) => items.push((seq, env)),
                Err(e) => {
                    tracing::error!(subject = %m.subject, seq, error = %e, "invalid envelope; skipped");
                    stats.invalid += 1;
                    let _ = m.ack_with(AckKind::Term).await;
                }
            }
        }
        let rules = naming.clone();
        let (stored, dups) = writer
            .transaction(move |tx| project_batch(tx, &items, &rules))
            .await
            .map_err(|e| match e {
                DbError::Task(msg) => ReplayError::Projection(msg),
                other => other.into(),
            })?;
        stats.events += stored;
        stats.duplicates += dups;
        for m in &msgs {
            // Invalid ones were already terminated; a second ack is ignored by the server.
            if let Err(e) = m.ack().await {
                tracing::warn!(error = %e, "ack failed");
            }
        }
        if last_report.elapsed() >= PROGRESS_EVERY {
            last_report = Instant::now();
            let rate = stats.events as f64 / started.elapsed().as_secs_f64().max(0.001);
            tracing::info!(
                processed = stats.events,
                last_seq_seen = last_processed,
                of = last_seq,
                rate = format!("{rate:.0}/s"),
                "replay progress"
            );
        }
        if last_processed >= last_seq {
            let ci = consumer.info().await.map_err(nats)?;
            if ci.num_pending == 0 {
                break;
            }
        }
    }
    if let Err(e) = stream.delete_consumer(CONSUMER).await {
        tracing::warn!(error = %e, "cannot delete replay consumer; it expires on its own");
    }
    stats.videos = writer
        .call(|c| Ok(c.query_row("SELECT COUNT(*) FROM videos", [], |r| r.get(0))?))
        .await?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_spec_is_valid() {
        spec(500).validate().unwrap();
    }

    #[test]
    fn empty_db_is_accepted_and_filled_db_rejected() {
        let (writer, _r) = crate::db::open_in_memory(1).unwrap();
        assert!(
            writer
                .call_blocking(|c| Ok(ensure_empty(c).is_ok()))
                .unwrap()
        );
        writer
            .call_blocking(|c| {
                c.execute(
                    "INSERT INTO events (id, type, version, source, time, data)
                     VALUES ('01JD7W3K5Q8Z9X2M4N6P8R0T1V', 'x', 1, 's', 't', '{}')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let err = writer
            .call_blocking(|c| Ok(ensure_empty(c).unwrap_err()))
            .unwrap();
        assert!(matches!(err, ReplayError::NotEmpty(1)));
        assert!(err.to_string().contains("rebuild"));
    }

    #[test]
    fn partial_history_detection() {
        assert!(!check_history(0, 0, false).unwrap());
        assert!(!check_history(10, 1, false).unwrap());
        assert!(matches!(
            check_history(10, 5, false),
            Err(ReplayError::Partial(5))
        ));
        assert!(check_history(10, 5, true).unwrap());
    }

    #[test]
    fn termination_criterion() {
        assert!(is_done(100, 100, 0, 0));
        assert!(is_done(100, 100, 3, 0));
        assert!(!is_done(50, 100, 50, 0));
        assert!(!is_done(50, 100, 0, 5));
        // Nothing pending although the target was not reached (e.g. trailing foreign subject).
        assert!(is_done(50, 100, 0, 0));
    }
}
