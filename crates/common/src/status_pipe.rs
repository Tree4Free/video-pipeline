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
//!   Lines still queued at exit may be lost.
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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

use serde_json::Value;

use crate::generated::Envelope;

/// Maximum line length in bytes, including the trailing `\n`.
pub const STATUS_LINE_MAX_BYTES: usize = 16 * 1024;
/// Capacity of the queue between `mirror` and the writer thread.
pub const STATUS_QUEUE_CAPACITY: usize = 256;
/// A `debug` log is written for every this many dropped lines.
const DROP_LOG_EVERY: u64 = 100;

#[derive(Debug, thiserror::Error)]
pub enum StatusPipeError {
    #[error("VP_STATUS_PIPE must be an absolute path, got '{}'", .0.display())]
    NotAbsolute(PathBuf),
}

/// Handle to the status pipe; cheap to clone.
#[derive(Clone)]
pub struct StatusMirror {
    tx: SyncSender<Vec<u8>>,
    disabled: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
}

impl std::fmt::Debug for StatusMirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusMirror")
            .field("disabled", &self.disabled.load(Ordering::Relaxed))
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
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
        let spawned = std::thread::Builder::new()
            .name("status-pipe".into())
            .spawn(move || writer_loop(file, rx, &flag));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "cannot start status pipe writer, continuing without mirror");
            return Ok(None);
        }
        Ok(Some(Self {
            tx,
            disabled,
            dropped: Arc::new(AtomicU64::new(0)),
        }))
    }

    /// Mirrors a successfully published envelope; never blocks and never fails.
    pub fn mirror(&self, subject: &str, envelope: &Envelope) {
        if self.is_disabled() {
            return;
        }
        let Ok(event) = serde_json::to_value(envelope) else {
            return;
        };
        let Some(line) = encode_line_value(subject, event) else {
            self.count_drop("line too large");
            return;
        };
        match self.tx.try_send(line) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.count_drop("queue full"),
            Err(TrySendError::Disconnected(_)) => {
                self.disabled.store(true, Ordering::Relaxed);
            }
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

fn writer_loop(mut file: File, rx: Receiver<Vec<u8>>, disabled: &AtomicBool) {
    while let Ok(line) = rx.recv() {
        if let Err(e) = file.write_all(&line) {
            tracing::warn!(error = %e, "status pipe write failed, mirror disabled");
            break;
        }
    }
    disabled.store(true, Ordering::Relaxed);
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
