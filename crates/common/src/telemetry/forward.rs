//! Forwarding of log records over Core-NATS (`vp.log.batch.<service>`, #366).
//!
//! * [`ForwardLayer`] turns every `tracing` event into a [`LogRecord`] (secrets masked, see
//!   [`super::redact`]) and puts it into the process-wide [`LogBuffer`]. It never blocks: no I/O,
//!   no `await`, only a briefly held mutex. When the buffer is full the oldest record is
//!   discarded and counted.
//! * [`spawn_forwarder`] starts the task that sends the buffer content as `log.batch` events
//!   (at most [`MAX_BATCH_RECORDS`] records and [`MAX_BATCH_BYTES`] per batch, at most one round
//!   per [`FLUSH_INTERVAL`]). A failed batch is dropped and counted in `dropped` of the next
//!   batch; there is no retry queue. Each outage is reported with one warning.
//! * Events from `async_nats*` and from this module tree are never forwarded, so errors of the
//!   forwarder itself cannot feed back into the buffer.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Number, Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

use super::redact::{REDACTED, is_sensitive_key, redact_text};
use crate::generated::{LogBatchV1, ServiceName};
use crate::nats::{EventContext, Publisher};

/// Capacity of the in-process buffer (records).
pub const BUFFER_CAPACITY: usize = 10_000;
/// Upper bound of records per `log.batch` (schema `maxItems`).
pub const MAX_BATCH_RECORDS: usize = 500;
/// Upper bound of the encoded records per `log.batch`.
pub const MAX_BATCH_BYTES: usize = 256 * 1024;
/// Minimum distance between two send rounds.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
/// Batches sent per round at most (so a flood cannot starve the interval).
const MAX_BATCHES_PER_ROUND: usize = 10;
/// Upper bound for one publish (including the flush).
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for the last flush during shutdown (like the final heartbeat).
pub const FINAL_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// Limits from `schemas/events/log.batch.v1.schema.json`.
const MAX_TARGET_CHARS: usize = 256;
const MAX_MESSAGE_CHARS: usize = 8192;
const MAX_FIELD_VALUE_CHARS: usize = 1024;
const MAX_FIELDS: usize = 32;

/// Targets that are never forwarded (prefix match).
const EXCLUDED_TARGETS: &[&str] = &["async_nats", "vp_common::telemetry"];

fn is_excluded(target: &str) -> bool {
    EXCLUDED_TARGETS.iter().any(|p| target.starts_with(p))
}

/// One log entry as it goes into `log.batch`.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    pub ts: DateTime<Utc>,
    pub level: &'static str,
    pub target: String,
    pub message: String,
    pub fields: Map<String, Value>,
    pub video_id: Option<String>,
    encoded_len: usize,
}

impl LogRecord {
    /// Applies the schema limits and masks secrets. `fields` values are scalars.
    pub fn new(
        ts: DateTime<Utc>,
        level: &'static str,
        target: &str,
        message: &str,
        raw_fields: Vec<(String, Value)>,
    ) -> Self {
        let mut fields = Map::new();
        let mut video_id = None;
        for (name, value) in raw_fields {
            if fields.len() >= MAX_FIELDS && !fields.contains_key(&name) {
                continue;
            }
            if name == "video_id" {
                if let Value::String(s) = &value {
                    if is_ulid(s) {
                        video_id = Some(s.clone());
                    }
                }
            }
            let value = if is_sensitive_key(&name) {
                Value::String(REDACTED.into())
            } else if let Value::String(s) = value {
                Value::String(truncate_chars(&redact_text(&s), MAX_FIELD_VALUE_CHARS))
            } else {
                value
            };
            fields.insert(name, value);
        }
        let mut record = Self {
            ts,
            level,
            target: truncate_chars(target, MAX_TARGET_CHARS),
            message: truncate_chars(&redact_text(message), MAX_MESSAGE_CHARS),
            fields,
            video_id,
            encoded_len: 0,
        };
        record.encoded_len = record.to_json().to_string().len() + 1;
        record
    }

    /// JSON as in `log.batch.records[]`.
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "ts": self.ts.to_rfc3339_opts(SecondsFormat::Millis, true),
            "level": self.level,
            "target": self.target,
            "message": self.message,
            "fields": self.fields,
        });
        if let Some(id) = &self.video_id {
            v["video_id"] = Value::String(id.clone());
        }
        v
    }

    /// Size of the record in a batch (JSON bytes plus separator).
    pub fn encoded_len(&self) -> usize {
        self.encoded_len
    }
}

fn is_ulid(s: &str) -> bool {
    ulid::Ulid::from_string(s).is_ok_and(|u| u.to_string() == s)
}

/// Shortens to at most `max` characters; an ellipsis marks the cut.
fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_string(),
        Some(_) => {
            let keep = s
                .char_indices()
                .nth(max - 1)
                .map_or(s.len(), |(idx, _)| idx);
            format!("{}…", &s[..keep])
        }
    }
}

/// Records taken from the buffer for one `log.batch`.
#[derive(Debug)]
pub struct Batch {
    pub records: Vec<LogRecord>,
    /// Records discarded since the previous batch.
    pub dropped: u64,
}

struct Inner {
    queue: VecDeque<LogRecord>,
    dropped: u64,
}

/// Bounded FIFO between the logging call sites and the forwarder task.
pub struct LogBuffer {
    inner: Mutex<Inner>,
    notify: Notify,
    capacity: usize,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                queue: VecDeque::new(),
                dropped: 0,
            }),
            notify: Notify::new(),
            capacity: capacity.max(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Never blocks. On overflow the oldest record is discarded and counted.
    pub fn push(&self, record: LogRecord) {
        {
            let mut inner = self.lock();
            if inner.queue.len() >= self.capacity {
                inner.queue.pop_front();
                inner.dropped = inner.dropped.saturating_add(1);
            }
            inner.queue.push_back(record);
        }
        self.notify.notify_one();
    }

    pub fn len(&self) -> usize {
        self.lock().queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Discarded records not yet reported in a batch.
    pub fn dropped(&self) -> u64 {
        self.lock().dropped
    }

    /// Counts records that could not be sent (they are reported with the next batch).
    pub fn add_dropped(&self, n: u64) {
        let mut inner = self.lock();
        inner.dropped = inner.dropped.saturating_add(n);
    }

    /// Takes up to `max_records` records of together at most `max_bytes` (at least one) and the
    /// pending `dropped` counter. `None` while the buffer is empty.
    pub fn take_batch(&self, max_records: usize, max_bytes: usize) -> Option<Batch> {
        let mut inner = self.lock();
        let mut records = Vec::new();
        let mut bytes = 0usize;
        while records.len() < max_records {
            let Some(next) = inner.queue.front() else {
                break;
            };
            if !records.is_empty() && bytes + next.encoded_len() > max_bytes {
                break;
            }
            bytes += next.encoded_len();
            records.extend(inner.queue.pop_front());
        }
        if records.is_empty() {
            return None;
        }
        Some(Batch {
            records,
            dropped: std::mem::take(&mut inner.dropped),
        })
    }

    /// Resolves when records were pushed since the last call.
    pub async fn notified(&self) {
        self.notify.notified().await;
    }
}

static BUFFER: OnceLock<Arc<LogBuffer>> = OnceLock::new();

/// The process-wide buffer; `None` until [`super::init`] installed forwarding.
pub fn global_buffer() -> Option<Arc<LogBuffer>> {
    BUFFER.get().cloned()
}

pub(super) fn install_global_buffer(buffer: Arc<LogBuffer>) {
    let _ = BUFFER.set(buffer);
}

/// `tracing` layer that feeds a [`LogBuffer`]. Level filtering is done by the caller
/// (`Layer::with_filter`).
pub struct ForwardLayer {
    buffer: Arc<LogBuffer>,
}

impl ForwardLayer {
    pub fn new(buffer: Arc<LogBuffer>) -> Self {
        Self { buffer }
    }
}

impl<S: Subscriber> Layer<S> for ForwardLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        if is_excluded(meta.target()) {
            return;
        }
        let mut visitor = Visitor::default();
        event.record(&mut visitor);
        self.buffer.push(LogRecord::new(
            Utc::now(),
            meta.level().as_str(),
            meta.target(),
            &visitor.message,
            visitor.fields,
        ));
    }
}

#[derive(Default)]
struct Visitor {
    message: String,
    fields: Vec<(String, Value)>,
}

impl Visitor {
    fn put(&mut self, field: &Field, value: Value) {
        if field.name() == "message" {
            self.message = match value {
                Value::String(s) => s,
                other => other.to_string(),
            };
        } else if self.fields.len() < MAX_FIELDS * 2 {
            self.fields.push((field.name().to_string(), value));
        }
    }
}

impl Visit for Visitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Value::String(value.to_string()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, Value::Number(value.into()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, Value::Number(value.into()));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        let v =
            Number::from_f64(value).map_or_else(|| Value::String(value.to_string()), Value::Number);
        self.put(field, v);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, Value::Bool(value));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.put(field, Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field, Value::String(format!("{value:?}")));
    }
}

/// Builds the typed payload; fails only if a record violates the schema limits.
pub fn build_batch(
    service: ServiceName,
    instance: &str,
    batch: &Batch,
) -> Result<LogBatchV1, serde_json::Error> {
    serde_json::from_value(json!({
        "service": service,
        "instance": instance,
        "dropped": batch.dropped,
        "records": batch.records.iter().map(LogRecord::to_json).collect::<Vec<_>>(),
    }))
}

/// Starts the forwarder on the global buffer; `None` when forwarding was not installed
/// (`telemetry::init` not called or `VP_LOG_FORWARD_LEVEL=off`).
///
/// `shutdown` stops the task after a final flush of at most [`FINAL_FLUSH_TIMEOUT`].
pub fn spawn_forwarder(
    publisher: Publisher,
    service: ServiceName,
    instance: Arc<str>,
    shutdown: CancellationToken,
) -> Option<JoinHandle<()>> {
    global_buffer().map(|buffer| {
        spawn_forwarder_with(
            buffer,
            publisher,
            service,
            instance,
            shutdown,
            FLUSH_INTERVAL,
        )
    })
}

/// Like [`spawn_forwarder`] with an explicit buffer and round interval.
pub fn spawn_forwarder_with(
    buffer: Arc<LogBuffer>,
    publisher: Publisher,
    service: ServiceName,
    instance: Arc<str>,
    shutdown: CancellationToken,
    interval: Duration,
) -> JoinHandle<()> {
    let forwarder = Forwarder {
        ctx: EventContext::origin().with_subject(format!("service/{instance}")),
        suffix: service.to_string(),
        buffer,
        publisher,
        service,
        instance,
        failing: false,
    };
    tokio::spawn(forwarder.run(shutdown, interval))
}

struct Forwarder {
    buffer: Arc<LogBuffer>,
    publisher: Publisher,
    service: ServiceName,
    instance: Arc<str>,
    suffix: String,
    ctx: EventContext,
    /// An outage is ongoing (one warning was logged).
    failing: bool,
}

impl Forwarder {
    async fn run(mut self, shutdown: CancellationToken, interval: Duration) {
        loop {
            if self.buffer.is_empty() {
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = self.buffer.notified() => {}
                }
            }
            self.send_round().await;
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(interval) => {}
            }
        }
        if tokio::time::timeout(FINAL_FLUSH_TIMEOUT, self.send_round())
            .await
            .is_err()
        {
            tracing::warn!(
                timeout_ms = FINAL_FLUSH_TIMEOUT.as_millis() as u64,
                "final log flush skipped: NATS not reachable"
            );
        }
    }

    async fn send_round(&mut self) {
        for _ in 0..MAX_BATCHES_PER_ROUND {
            let Some(batch) = self.buffer.take_batch(MAX_BATCH_RECORDS, MAX_BATCH_BYTES) else {
                return;
            };
            if !self.send(batch).await {
                return;
            }
        }
    }

    /// Sends one batch; a failure drops it (counted for the next batch) and returns `false`.
    async fn send(&mut self, batch: Batch) -> bool {
        let lost = batch.records.len() as u64 + batch.dropped;
        let result = match build_batch(self.service, &self.instance, &batch) {
            Ok(payload) => tokio::time::timeout(
                SEND_TIMEOUT,
                self.publisher
                    .publish_to::<LogBatchV1>(&self.suffix, &payload, &self.ctx),
            )
            .await
            .map_err(|_| format!("send timed out after {SEND_TIMEOUT:?}"))
            .and_then(|r| r.map(drop).map_err(|e| e.to_string())),
            Err(e) => Err(format!("invalid log batch: {e}")),
        };
        match result {
            Ok(()) => {
                if std::mem::take(&mut self.failing) {
                    tracing::info!("log forwarding resumed");
                }
                true
            }
            Err(error) => {
                self.buffer.add_dropped(lost);
                if !std::mem::replace(&mut self.failing, true) {
                    tracing::warn!(
                        %error,
                        "log forwarding failed, dropping batches until NATS is reachable"
                    );
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use tracing_subscriber::filter::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::nats::{NatsConfig, Source, connect};

    const BASE: &str = "https://schemas.video-pipeline.invalid/";
    const VIDEO_ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

    fn schemas() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
    }

    fn read_json(rel: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(schemas().join(rel)).unwrap()).unwrap()
    }

    /// Validator for the `log.batch` payload schema.
    fn batch_validator() -> jsonschema::Validator {
        let mut registry = jsonschema::Registry::new();
        for rel in [
            "defs/ulid.schema.json",
            "defs/video-id.schema.json",
            "defs/service-name.schema.json",
        ] {
            registry = registry
                .add(format!("{BASE}{rel}"), read_json(rel))
                .unwrap();
        }
        let registry = registry.prepare().unwrap();
        let mut schema = read_json("events/log.batch.v1.schema.json");
        schema["$id"] = format!("{BASE}events/log.batch.v1.schema.json").into();
        jsonschema::options()
            .with_registry(&registry)
            .build(&schema)
            .unwrap()
    }

    fn assert_valid(v: &jsonschema::Validator, value: &Value) {
        let errors: Vec<String> = v.iter_errors(value).map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "{errors:#?}");
    }

    fn record(message: &str) -> LogRecord {
        LogRecord::new(Utc::now(), "INFO", "vp_test", message, Vec::new())
    }

    /// Runs `f` with a subscriber that only forwards (level `level`) into `buffer`.
    fn with_forwarding<R>(
        buffer: &Arc<LogBuffer>,
        level: tracing::level_filters::LevelFilter,
        f: impl FnOnce() -> R,
    ) -> R {
        let subscriber = tracing_subscriber::registry()
            .with(ForwardLayer::new(buffer.clone()).with_filter(level));
        tracing::subscriber::with_default(subscriber, f)
    }

    fn take_all(buffer: &LogBuffer) -> Vec<LogRecord> {
        let mut out = Vec::new();
        while let Some(b) = buffer.take_batch(usize::MAX, usize::MAX) {
            out.extend(b.records);
        }
        out
    }

    #[test]
    fn does_not_block_without_nats() {
        let buffer = Arc::new(LogBuffer::new(BUFFER_CAPACITY));
        let started = Instant::now();
        with_forwarding(&buffer, LevelFilter::INFO, || {
            for i in 0..20_000 {
                tracing::info!(target: "vp_test", i, "burst");
            }
        });
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "logging must not wait for anything"
        );
        assert_eq!(buffer.len(), BUFFER_CAPACITY);
        assert_eq!(buffer.dropped(), 10_000);
        // the newest records survive
        let kept = take_all(&buffer);
        assert_eq!(kept.first().unwrap().fields["i"], 10_000);
        assert_eq!(kept.last().unwrap().fields["i"], 19_999);
    }

    use tracing::level_filters::LevelFilter;

    #[test]
    fn extracts_message_fields_and_video_id() {
        let buffer = Arc::new(LogBuffer::new(10));
        with_forwarding(&buffer, LevelFilter::INFO, || {
            tracing::warn!(target: "vp_test",
                video_id = VIDEO_ID,
                count = 3u64,
                delta = -4i64,
                ratio = 0.5,
                ok = true,
                path = %"work/a.mp4",
                "ingest {} done",
                "x"
            );
        });
        let r = take_all(&buffer).remove(0);
        assert_eq!(r.level, "WARN");
        assert_eq!(r.message, "ingest x done");
        assert_eq!(r.target, "vp_test");
        assert_eq!(r.video_id.as_deref(), Some(VIDEO_ID));
        assert_eq!(r.fields["video_id"], VIDEO_ID);
        assert_eq!(r.fields["count"], 3);
        assert_eq!(r.fields["delta"], -4);
        assert_eq!(r.fields["ratio"], 0.5);
        assert_eq!(r.fields["ok"], true);
        assert_eq!(r.fields["path"], "work/a.mp4");
        assert!(!r.fields.contains_key("message"));
    }

    #[test]
    fn invalid_video_id_is_not_promoted() {
        let buffer = Arc::new(LogBuffer::new(10));
        with_forwarding(&buffer, LevelFilter::INFO, || {
            tracing::info!(target: "vp_test", video_id = "not-a-ulid", "a");
            tracing::info!(target: "vp_test", video_id = VIDEO_ID.to_lowercase(), "b");
            tracing::info!(target: "vp_test", video_id = 42u64, "c");
        });
        for r in take_all(&buffer) {
            assert_eq!(r.video_id, None, "{r:?}");
            assert!(r.fields.contains_key("video_id"));
        }
    }

    #[test]
    fn masks_secrets_and_truncates() {
        let buffer = Arc::new(LogBuffer::new(10));
        let long = "ä".repeat(MAX_MESSAGE_CHARS + 50);
        let long_field = "x".repeat(MAX_FIELD_VALUE_CHARS + 1);
        with_forwarding(&buffer, LevelFilter::INFO, || {
            tracing::info!(target: "vp_test",
                password = "hunter2",
                api_key = 42u64,
                url = "nats://vp:hunter2@nas:4222",
                long = long_field.as_str(),
                "connect {} with Bearer abc.def",
                "nats://vp:hunter2@nas:4222"
            );
            tracing::info!(target: "vp_test", "{long}");
        });
        let mut recs = take_all(&buffer);
        let long_rec = recs.pop().unwrap();
        assert_eq!(long_rec.message.chars().count(), MAX_MESSAGE_CHARS);
        assert!(long_rec.message.ends_with('…'));
        let r = recs.pop().unwrap();
        assert_eq!(r.message, "connect nats://vp:***@nas:4222 with Bearer ***");
        assert_eq!(r.fields["password"], REDACTED);
        assert_eq!(r.fields["api_key"], REDACTED);
        assert_eq!(r.fields["url"], "nats://vp:***@nas:4222");
        let field = r.fields["long"].as_str().unwrap();
        assert_eq!(field.chars().count(), MAX_FIELD_VALUE_CHARS);
        assert!(field.ends_with('…'));
    }

    #[test]
    fn caps_field_count() {
        let rec = LogRecord::new(
            Utc::now(),
            "INFO",
            "t",
            "m",
            (0..100)
                .map(|i| (format!("f{i}"), Value::from(i)))
                .collect(),
        );
        assert_eq!(rec.fields.len(), MAX_FIELDS);
    }

    #[test]
    fn excluded_targets_are_not_forwarded() {
        let buffer = Arc::new(LogBuffer::new(10));
        with_forwarding(&buffer, LevelFilter::TRACE, || {
            tracing::info!(target: "async_nats::connector", "reconnecting");
            tracing::warn!(target: "vp_common::telemetry::forward", "own error");
            tracing::info!(target: "vp_common::telemetry", "init");
            tracing::info!(target: "vp_common::nats", "kept");
        });
        let recs = take_all(&buffer);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].target, "vp_common::nats");
    }

    #[test]
    fn forward_level_is_independent_of_stdout_filter() {
        #[derive(Clone, Default)]
        struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
            type Writer = Sink;
            fn make_writer(&'a self) -> Sink {
                self.clone()
            }
        }

        let stdout = Sink::default();
        let buffer = Arc::new(LogBuffer::new(10));
        let (level, invalid) = super::super::parse_forward_level(Some("warn"));
        assert!(invalid.is_none());
        let subscriber = tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(stdout.clone())
                    .with_filter(EnvFilter::new("debug")),
            )
            .with(ForwardLayer::new(buffer.clone()).with_filter(level));
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target: "vp_test", "only on stdout");
            tracing::info!(target: "vp_test", "also only on stdout");
            tracing::warn!(target: "vp_test", "both");
            tracing::error!(target: "vp_test", "both too");
        });
        let text = String::from_utf8(stdout.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 4, "{text}");
        let messages: Vec<_> = take_all(&buffer).into_iter().map(|r| r.message).collect();
        assert_eq!(messages, ["both", "both too"]);
    }

    #[test]
    fn batches_respect_limits_and_validate() {
        let buffer = Arc::new(LogBuffer::new(BUFFER_CAPACITY));
        // many small records: the record limit applies
        for i in 0..1200 {
            buffer.push(record(&format!("small {i}")));
        }
        // a few big records: the byte limit applies
        let big = "x".repeat(MAX_MESSAGE_CHARS);
        for _ in 0..100 {
            buffer.push(record(&big));
        }
        buffer.add_dropped(7);

        let validator = batch_validator();
        let mut batches = 0;
        let mut total = 0;
        let mut first = true;
        while let Some(batch) = buffer.take_batch(MAX_BATCH_RECORDS, MAX_BATCH_BYTES) {
            batches += 1;
            total += batch.records.len();
            assert!(batch.records.len() <= MAX_BATCH_RECORDS);
            let bytes: usize = batch.records.iter().map(LogRecord::encoded_len).sum();
            assert!(bytes <= MAX_BATCH_BYTES, "{bytes}");
            // `dropped` is reported once
            assert_eq!(batch.dropped, if first { 7 } else { 0 });
            first = false;
            let payload = build_batch(ServiceName::Analyzer, "analyzer@t", &batch).unwrap();
            let value = serde_json::to_value(&payload).unwrap();
            assert_valid(&validator, &value);
            assert!(value.to_string().len() < MAX_BATCH_BYTES + 1024);
        }
        assert_eq!(total, 1300);
        assert!(batches >= 3 + 100 / 30, "{batches}");
        assert!(buffer.take_batch(10, 10).is_none());
    }

    #[test]
    fn oversized_single_record_is_still_sent() {
        let buffer = LogBuffer::new(4);
        buffer.push(record("a"));
        let batch = buffer.take_batch(10, 1).unwrap();
        assert_eq!(batch.records.len(), 1);
    }

    #[test]
    fn example_matches_record_shape() {
        let example = read_json("examples/log.batch.v1.json");
        let data = example["data"].clone();
        assert_valid(&batch_validator(), &data);
        let typed: LogBatchV1 = serde_json::from_value(data).unwrap();
        assert_eq!(typed.records.len(), 2);
    }

    /// Counts forwarder warnings (target `vp_common::telemetry::forward`).
    #[derive(Clone, Default)]
    struct WarnCount(Arc<AtomicUsize>);

    impl<S: Subscriber> Layer<S> for WarnCount {
        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            let meta = event.metadata();
            if *meta.level() == tracing::Level::WARN
                && meta.target().starts_with("vp_common::telemetry::forward")
            {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn send_failures_warn_once_and_do_not_feed_back() {
        let warnings = WarnCount::default();
        let buffer = Arc::new(LogBuffer::new(BUFFER_CAPACITY));
        let subscriber = tracing_subscriber::registry()
            .with(warnings.clone())
            .with(ForwardLayer::new(buffer.clone()).with_filter(LevelFilter::TRACE));
        let _guard = tracing::subscriber::set_default(subscriber);

        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let client = connect(&NatsConfig::new(format!("nats://127.0.0.1:{port}"), "t"))
            .await
            .unwrap();
        let publisher = Publisher::new(client, Source::new("sorter", "t").unwrap())
            .with_flush_timeout(Duration::from_millis(50));
        let shutdown = CancellationToken::new();
        let task = spawn_forwarder_with(
            buffer.clone(),
            publisher,
            ServiceName::Sorter,
            "sorter@t".into(),
            shutdown.clone(),
            Duration::from_millis(10),
        );

        // Three rounds, each one fails.
        for round in 0..3 {
            tracing::info!(target: "vp_test", round, "work");
            let wanted = round + 1;
            tokio::time::timeout(Duration::from_secs(5), async {
                while buffer.dropped() < wanted || !buffer.is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("batch is dropped after the failed send");
        }
        // Several rounds failed, but only the first one logged a warning (the connection's own
        // reconnect messages may add records; the warning itself is excluded, see
        // `excluded_targets_are_not_forwarded`).
        assert!(buffer.dropped() >= 3);
        assert_eq!(warnings.0.load(Ordering::SeqCst), 1);

        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("forwarder stops")
            .unwrap();
    }
}
