//! Status pipe (`VP_STATUS_PIPE`, #303): mirrors every successfully published event to a FIFO.
//!
//! The Mac app creates a FIFO, opens its read end and passes the absolute path in
//! `VP_STATUS_PIPE`. Each event the [`crate::nats::Publisher`] published successfully (JetStream
//! after the PubAck, core NATS after the flush, heartbeats included) is written as one JSON
//! line `{"subject": "<nats subject>", "event": <envelope as published>}`.
//!
//! * Lines are at most [`STATUS_LINE_MAX_BYTES`] including the `\n`. If an envelope does not
//!   fit, `event.data` is replaced by `null` and `"data_omitted": true` is added; if the line is
//!   still too large it is dropped.
//! * The mirror never stalls or breaks the service: publishing only does a non-blocking enqueue
//!   into a bounded queue (a full queue drops the line); a dedicated thread does the blocking
//!   writes. A write error (`EPIPE`, `EBADF`, ...) logs one warning and disables the mirror.
//! * On a regular stop [`StatusMirror::close`] writes the still queued lines for at most
//!   [`STATUS_CLOSE_TIMEOUT`] and then stops the writer (the reader sees EOF). Lines queued
//!   behind a reader that does not read, or at a hard exit (forced exit after
//!   `SHUTDOWN_DEADLINE`, second signal), are lost.
//! * A FIFO path instead of an inherited fd: the workspace forbids `unsafe`, and an inherited fd
//!   would leak into `ffmpeg`/`SvtAv1EncApp`. A FIFO opened here is close-on-exec.
//!
//! The Python runtime (`hash_service.runtime.status_pipe`) behaves identically; the shared test
//! vectors live in `tests/fixtures/status_pipe/vectors.json`. The limit equals the Swift
//! `LineSplitter` default in the Mac app; change both together.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError, channel, sync_channel,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::generated::Envelope;

/// Maximum line length in bytes, including the trailing `\n`.
pub const STATUS_LINE_MAX_BYTES: usize = 16 * 1024;
/// Capacity of the queue between `mirror` and the writer thread.
pub const STATUS_QUEUE_CAPACITY: usize = 256;
/// Upper bound for [`StatusMirror::close`] at the end of a regular stop.
pub const STATUS_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// Retry step while the queue is full during [`StatusMirror::close`].
const CLOSE_RETRY_STEP: Duration = Duration::from_millis(5);
/// A `debug` log is written for every this many dropped lines.
const DROP_LOG_EVERY: u64 = 100;

#[derive(Debug, thiserror::Error)]
pub enum StatusPipeError {
    #[error("VP_STATUS_PIPE must be an absolute path, got '{}'", .0.display())]
    NotAbsolute(PathBuf),
}

/// Queue element: a line to write, or the stop sentinel of [`StatusMirror::close`].
enum Msg {
    Line(Vec<u8>),
    Stop,
}

/// Handle to the status pipe; cheap to clone.
#[derive(Clone)]
pub struct StatusMirror {
    tx: SyncSender<Msg>,
    disabled: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    /// Disconnects when the writer thread ends (its `Sender` is dropped); taken by `close`.
    done: Arc<Mutex<Option<Receiver<()>>>>,
}

impl std::fmt::Debug for StatusMirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusMirror")
            .field("disabled", &self.disabled.load(Ordering::Relaxed))
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

/// Validates the configured path; empty counts as unset.
pub fn validate_path(path: &Path) -> Result<Option<&Path>, StatusPipeError> {
    if path.as_os_str().is_empty() {
        return Ok(None);
    }
    if !path.is_absolute() {
        return Err(StatusPipeError::NotAbsolute(path.to_path_buf()));
    }
    Ok(Some(path))
}

impl StatusMirror {
    /// Opens the FIFO at `path` for writing without blocking.
    ///
    /// Returns `Ok(None)` (after a `warn` log) if there is no reader (`ENXIO`), the path does
    /// not exist or is not a FIFO: the service must not fail because of the mirror. Only a
    /// relative path is an error.
    pub fn open(path: &Path) -> Result<Option<Self>, StatusPipeError> {
        let Some(path) = validate_path(path)? else {
            return Ok(None);
        };
        let file = match open_fifo(path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "status pipe unavailable, continuing without mirror");
                return Ok(None);
            }
        };
        let (tx, rx) = sync_channel(STATUS_QUEUE_CAPACITY);
        let disabled = Arc::new(AtomicBool::new(false));
        let flag = disabled.clone();
        let (done_tx, done_rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("status-pipe".into())
            .spawn(move || writer_loop(file, rx, &flag, done_tx));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "cannot start status pipe writer, continuing without mirror");
            return Ok(None);
        }
        Ok(Some(Self {
            tx,
            disabled,
            dropped: Arc::new(AtomicU64::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
            done: Arc::new(Mutex::new(Some(done_rx))),
        }))
    }

    /// Mirrors a successfully published envelope; never blocks and never fails.
    pub fn mirror(&self, subject: &str, envelope: &Envelope) {
        if self.is_disabled() || self.closed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(event) = serde_json::to_value(envelope) else {
            return;
        };
        let Some(line) = encode_line_value(subject, event) else {
            self.count_drop("line too large");
            return;
        };
        match self.tx.try_send(Msg::Line(line)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.count_drop("queue full"),
            Err(TrySendError::Disconnected(_)) => {
                self.disabled.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Writes the queued lines for at most `timeout`, then stops the writer (the reader sees
    /// EOF). Afterwards [`StatusMirror::mirror`] is a no-op. Idempotent, never blocks longer
    /// than `timeout` (plus scheduling jitter), never panics. Lines still queued when the
    /// timeout expires (reader not reading) are lost.
    pub fn close(&self, timeout: Duration) {
        if self.closed.swap(true, Ordering::AcqRel) || self.is_disabled() {
            return;
        }
        let deadline = Instant::now() + timeout;
        // Enqueue the stop sentinel without blocking; retry while the queue is full.
        loop {
            match self.tx.try_send(Msg::Stop) {
                Ok(()) => break,
                Err(TrySendError::Disconnected(_)) => return,
                Err(TrySendError::Full(_)) => {
                    let now = Instant::now();
                    if now >= deadline {
                        tracing::debug!("status pipe close: reader stalled, queued lines lost");
                        return;
                    }
                    std::thread::sleep(CLOSE_RETRY_STEP.min(deadline - now));
                }
            }
        }
        let done = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(done) = done else {
            return;
        };
        // Nothing is ever sent: `Disconnected` means the writer thread has ended.
        if let Err(RecvTimeoutError::Timeout) =
            done.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            tracing::debug!("status pipe close: timed out, queued lines lost");
        }
    }

    /// Number of lines dropped (queue full or too large).
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Whether the mirror has been disabled after a write error.
    pub fn is_disabled(&self) -> bool {
        self.disabled.load(Ordering::Relaxed)
    }

    fn count_drop(&self, reason: &str) {
        let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if n % DROP_LOG_EVERY == 1 {
            tracing::debug!(dropped = n, reason, "status pipe line dropped");
        }
    }
}

/// Opens the FIFO non-blocking (so a missing reader gives `ENXIO` instead of a hang) and
/// switches the descriptor to blocking mode for the writer thread.
fn open_fifo(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(nonblock_flag())
        .open(path)?;
    if !file.metadata()?.file_type().is_fifo() {
        return Err(std::io::Error::new(ErrorKind::InvalidInput, "not a FIFO"));
    }
    rustix::fs::fcntl_setfl(&file, rustix::fs::OFlags::empty())?;
    Ok(file)
}

fn nonblock_flag() -> i32 {
    // `OFlags` bits are the platform `O_*` values, which fit into `c_int`.
    i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or(0)
}

/// Ends on `Msg::Stop`, on a write error or when all senders are gone; `_done` is dropped on
/// return, which signals `StatusMirror::close`.
fn writer_loop(mut file: File, rx: Receiver<Msg>, disabled: &AtomicBool, _done: Sender<()>) {
    while let Ok(Msg::Line(line)) = rx.recv() {
        if let Err(e) = file.write_all(&line) {
            tracing::warn!(error = %e, "status pipe write failed, mirror disabled");
            break;
        }
    }
    disabled.store(true, Ordering::Relaxed);
    drop(file);
}

/// Builds the line for `subject` and the envelope as JSON (see the module docs for the 16 KiB
/// rule); `None` = drop the line.
pub(crate) fn encode_line_value(subject: &str, event: Value) -> Option<Vec<u8>> {
    let mut obj = serde_json::Map::new();
    obj.insert("subject".into(), Value::String(subject.to_string()));
    obj.insert("event".into(), event);
    let line = to_line(&obj)?;
    if line.len() <= STATUS_LINE_MAX_BYTES {
        return Some(line);
    }
    if let Some(Value::Object(ev)) = obj.get_mut("event") {
        ev.insert("data".into(), Value::Null);
    }
    obj.insert("data_omitted".into(), Value::Bool(true));
    to_line(&obj).filter(|l| l.len() <= STATUS_LINE_MAX_BYTES)
}

fn to_line(obj: &serde_json::Map<String, Value>) -> Option<Vec<u8>> {
    let mut line = serde_json::to_vec(obj).ok()?;
    line.push(b'\n');
    Some(line)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::*;

    fn mkfifo(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let status = Command::new("mkfifo").arg(&path).status().unwrap();
        assert!(status.success());
        path
    }

    fn open_reader(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .custom_flags(nonblock_flag())
            .open(path)
            .unwrap()
    }

    fn envelope_value(data: &Value) -> Value {
        json!({
            "id": "01JD7W0000000000000000000A",
            "source": "encoder@nas-01",
            "time": "2026-01-01T00:00:00.000Z",
            "type": "service.heartbeat",
            "version": 1,
            "data": data,
        })
    }

    #[test]
    fn shared_vectors() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/status_pipe/vectors.json");
        let doc: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(doc["max_bytes"], STATUS_LINE_MAX_BYTES);
        for v in doc["vectors"].as_array().unwrap() {
            let name = v["name"].as_str().unwrap();
            let mut event = v["envelope"].clone();
            if let Some(n) = v["data_filler_chars"].as_u64() {
                let ch = v["data_filler_char"].as_str().unwrap_or("x");
                event["data"]["filler"] = Value::String(ch.repeat(n as usize));
            }
            if let Some(n) = v["subject_filler_chars"].as_u64() {
                event["subject"] = Value::String(format!("video/{}", "a".repeat(n as usize)));
            }
            let got = encode_line_value(v["subject"].as_str().unwrap(), event.clone());
            let expect = v["expect"].as_str().unwrap();
            if expect == "dropped" {
                assert!(got.is_none(), "{name}: should be dropped");
                continue;
            }
            let line = got.unwrap_or_else(|| panic!("{name}: dropped"));
            assert!(line.len() <= STATUS_LINE_MAX_BYTES, "{name}: too long");
            assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1, "{name}");
            assert_eq!(line.last(), Some(&b'\n'), "{name}");
            let parsed: Value = serde_json::from_slice(&line).unwrap();
            let expected = match expect {
                "full" => json!({"subject": v["subject"], "event": event}),
                "data_omitted" => {
                    event["data"] = Value::Null;
                    json!({"subject": v["subject"], "event": event, "data_omitted": true})
                }
                other => panic!("{name}: unknown expectation {other}"),
            };
            assert_eq!(parsed, expected, "{name}");
        }
    }

    #[test]
    fn open_rejects_relative_path() {
        let err = StatusMirror::open(Path::new("relative/pipe")).unwrap_err();
        assert!(matches!(err, StatusPipeError::NotAbsolute(_)));
        assert!(StatusMirror::open(Path::new("")).unwrap().is_none());
    }

    #[test]
    fn open_without_fifo_or_reader_gives_none() {
        let dir = tempfile::tempdir().unwrap();
        // Missing path.
        assert!(
            StatusMirror::open(&dir.path().join("missing"))
                .unwrap()
                .is_none()
        );
        // Regular file.
        let file = dir.path().join("regular");
        std::fs::write(&file, b"").unwrap();
        assert!(StatusMirror::open(&file).unwrap().is_none());
        // FIFO without a reader: ENXIO, must not hang.
        let fifo = mkfifo(dir.path(), "noreader");
        let start = Instant::now();
        assert!(StatusMirror::open(&fifo).unwrap().is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    fn envelope(data: serde_json::Map<String, Value>) -> Envelope {
        let Value::Object(mut obj) = envelope_value(&Value::Object(data)) else {
            unreachable!()
        };
        obj.insert("type".into(), "service.heartbeat".into());
        serde_json::from_value(Value::Object(obj)).unwrap()
    }

    #[test]
    fn mirrors_lines_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "p");
        let mut reader = open_reader(&fifo);
        let mirror = StatusMirror::open(&fifo).unwrap().expect("mirror");
        let data = json!({"service": "encoder"}).as_object().unwrap().clone();
        mirror.mirror("vp.service.heartbeat", &envelope(data));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut buf = Vec::new();
        while !buf.ends_with(b"\n") {
            assert!(Instant::now() < deadline, "no line received");
            let mut chunk = [0u8; 4096];
            match reader.read(&mut chunk) {
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("{e}"),
            }
        }
        let v: Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(v["subject"], "vp.service.heartbeat");
        assert_eq!(v["event"]["id"], "01JD7W0000000000000000000A");
    }

    #[test]
    fn full_pipe_never_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "full");
        let _reader = open_reader(&fifo); // never read
        let mirror = StatusMirror::open(&fifo).unwrap().expect("mirror");
        let data = json!({"filler": "y".repeat(2000)})
            .as_object()
            .unwrap()
            .clone();
        let env = envelope(data);
        // No wall-clock threshold: serialization cost per call depends on CPU
        // load. "Blocked" means the loop never returns within a generous
        // deadline. The queue (256) plus the pipe (~32 lines) fill up after
        // ~300 calls, so every further line must be dropped.
        // On teardown the reader closes while the writer thread is stuck in
        // `write_all`; it ends with EPIPE and logs a harmless
        // "Broken pipe" warning.
        let iterations = STATUS_QUEUE_CAPACITY * 8;
        let worker = mirror.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..iterations {
                worker.mirror("vp.service.heartbeat", &env);
            }
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("mirror blocked");
        assert!(mirror.dropped() >= (iterations - STATUS_QUEUE_CAPACITY - 64) as u64);
        assert!(!mirror.is_disabled());
    }

    #[test]
    fn closed_reader_disables_mirror() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "closed");
        let reader = open_reader(&fifo);
        let mirror = StatusMirror::open(&fifo).unwrap().expect("mirror");
        drop(reader);
        let env = envelope(json!({"service": "encoder"}).as_object().unwrap().clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mirror.is_disabled() {
            assert!(Instant::now() < deadline, "mirror not disabled");
            mirror.mirror("vp.service.heartbeat", &env);
            std::thread::sleep(Duration::from_millis(10));
        }
        mirror.mirror("vp.service.heartbeat", &env); // no-op, no panic
    }

    fn read_to_eof(mut reader: File) -> Vec<u8> {
        let mut buf = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "no EOF");
            let mut chunk = [0u8; 8192];
            match reader.read(&mut chunk) {
                Ok(0) => return buf,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    #[test]
    fn close_writes_all_queued_lines() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "close");
        let reader = open_reader(&fifo); // not read yet: the writer hangs in `write_all`
        let mirror = StatusMirror::open(&fifo).unwrap().expect("mirror");
        let count = 40;
        for n in 0..count {
            let data = json!({"n": n, "filler": "z".repeat(2000)});
            mirror.mirror(
                "vp.service.heartbeat",
                &envelope(data.as_object().unwrap().clone()),
            );
        }
        assert_eq!(mirror.dropped(), 0);
        let reader = std::thread::spawn(move || read_to_eof(reader));
        mirror.close(Duration::from_secs(20));
        let buf = reader.join().unwrap();
        let lines: Vec<Value> = buf
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect();
        assert_eq!(lines.len(), count);
        for (i, l) in lines.iter().enumerate() {
            assert_eq!(l["event"]["data"]["n"], i);
        }
        assert_eq!(mirror.dropped(), 0);
    }

    #[test]
    fn close_returns_within_timeout_when_reader_stalls() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "stall");
        let _reader = open_reader(&fifo); // never read
        let mirror = StatusMirror::open(&fifo).unwrap().expect("mirror");
        let env = envelope(
            json!({"filler": "y".repeat(2000)})
                .as_object()
                .unwrap()
                .clone(),
        );
        // Fill queue and pipe. On teardown the reader closes while the writer thread is stuck
        // in `write_all`; it ends with EPIPE and logs a harmless "Broken pipe" warning.
        for _ in 0..STATUS_QUEUE_CAPACITY * 2 {
            mirror.mirror("vp.service.heartbeat", &env);
        }
        let closer = mirror.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let start = Instant::now();
            closer.close(Duration::from_millis(200));
            let _ = done_tx.send(start.elapsed());
        });
        let elapsed = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("close hung");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    }

    #[test]
    fn mirror_after_close_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "noop");
        let reader = open_reader(&fifo);
        let mirror = StatusMirror::open(&fifo).unwrap().expect("mirror");
        let env = envelope(json!({"service": "encoder"}).as_object().unwrap().clone());
        mirror.mirror("vp.service.heartbeat", &env);
        mirror.close(Duration::from_secs(5));
        let before = mirror.dropped();
        mirror.mirror("vp.service.heartbeat", &env);
        assert_eq!(mirror.dropped(), before);
        let buf = read_to_eof(reader);
        assert_eq!(buf.iter().filter(|b| **b == b'\n').count(), 1);
        let start = Instant::now();
        mirror.close(Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn close_on_disabled_mirror_returns_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "disabled");
        let reader = open_reader(&fifo);
        let mirror = StatusMirror::open(&fifo).unwrap().expect("mirror");
        drop(reader);
        let env = envelope(json!({"service": "encoder"}).as_object().unwrap().clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !mirror.is_disabled() {
            assert!(Instant::now() < deadline, "mirror not disabled");
            mirror.mirror("vp.service.heartbeat", &env);
            std::thread::sleep(Duration::from_millis(10));
        }
        let start = Instant::now();
        mirror.close(Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn opened_file_is_blocking_after_open() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = mkfifo(dir.path(), "flags");
        let _reader = open_reader(&fifo);
        let file = open_fifo(&fifo).unwrap();
        let flags = rustix::fs::fcntl_getfl(&file).unwrap();
        assert!(!flags.contains(rustix::fs::OFlags::NONBLOCK));
    }
}
