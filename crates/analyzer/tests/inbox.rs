//! Inbox loop end to end without NATS: real watcher, `run_inbox_loop`, `MemoryEmit`, fake prober (#362).

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use vp_analyzer::inbox::{DegradedReasons, InboxLoop, run_inbox_loop};
use vp_analyzer::ingest::{IngestOutcome, Ingestor, MemoryEmit};
use vp_analyzer::rejects::RejectRules;
use vp_analyzer::watcher::{self, StableFile, WatcherConfig};
use vp_common::nats::Source;
use vp_common::paths::StorageRoot;
use vp_common::pause::PauseGate;
use vp_common::probe::{ProbeError, ProbeRunner, Prober, RawProbeOutput};

struct FakeRunner;

impl ProbeRunner for FakeRunner {
    async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
        Ok(RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: serde_json::json!({
                "streams": [{
                    "codec_type": "video", "codec_name": "h264", "width": 1920,
                    "height": 1080, "avg_frame_rate": "25/1", "pix_fmt": "yuv420p"
                }],
                "format": { "format_name": "matroska,webm", "duration": "60", "size": "11" }
            })
            .to_string()
            .into_bytes(),
            stderr: String::new(),
        })
    }
}

struct Env {
    dir: tempfile::TempDir,
    emit: Arc<MemoryEmit>,
    ingestor: Arc<Ingestor<Arc<MemoryEmit>, FakeRunner>>,
    reasons: Arc<DegradedReasons>,
    health: Arc<Mutex<Option<String>>>,
    shutdown: CancellationToken,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    for d in ["inbox", "work", "rejected"] {
        fs::create_dir(dir.path().join(d)).unwrap();
    }
    let root = StorageRoot::new(dir.path()).unwrap();
    let emit = Arc::new(MemoryEmit::new());
    let ingestor = Arc::new(Ingestor::new(
        root,
        emit.clone(),
        Prober::new(FakeRunner),
        Source::new("analyzer", "test").unwrap(),
        RejectRules::default(),
    ));
    let health = Arc::new(Mutex::new(None));
    let sink = health.clone();
    let reasons = Arc::new(DegradedReasons::new(move |t| *sink.lock().unwrap() = t));
    Env {
        dir,
        emit,
        ingestor,
        reasons,
        health,
        shutdown: CancellationToken::new(),
    }
}

fn spawn_loop(env: &Env, rx: mpsc::Receiver<StableFile>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_inbox_loop(
        rx,
        env.ingestor.clone(),
        PauseGate::never_paused(),
        InboxLoop {
            backoff: vec![Duration::from_millis(100)],
            permission_backoff: vec![Duration::from_millis(50)],
            summary_window: Duration::from_millis(200),
            reasons: env.reasons.clone(),
            shutdown: env.shutdown.clone(),
            on_outcome: |_: IngestOutcome| {},
            on_error: |_: &str, _: &vp_analyzer::ingest::IngestError| {},
        },
    ))
}

fn stable(env: &Env, rel: &str) -> StableFile {
    let path = env.dir.path().join("inbox").join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"hello video").unwrap();
    StableFile {
        path,
        inbox_relpath: rel.to_owned(),
    }
}

async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timeout waiting for {what}");
}

fn count(env: &Env, ty: &str) -> usize {
    env.emit
        .sent()
        .iter()
        .filter(|(_, e)| &**e.type_ == ty)
        .count()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn nfd_file_is_ingested_end_to_end() {
    let env = env();
    let rel = "Ku\u{308}nstler/Lena Mu\u{308}ller - Lied.mp4";
    assert_ne!(vp_common::paths::nfc(rel), rel);
    let inbox = env.dir.path().join("inbox");
    fs::create_dir_all(inbox.join("Ku\u{308}nstler")).unwrap();
    fs::write(inbox.join(rel), b"hello video").unwrap();

    let rx = watcher::spawn(WatcherConfig {
        stability_period: Duration::from_millis(200),
        full_scan_interval: Duration::from_millis(300),
        poll_interval: Duration::from_millis(50),
        cleanup_delay: Duration::from_secs(3600),
        ..WatcherConfig::new(&inbox)
    })
    .unwrap();
    let handle = spawn_loop(&env, rx);

    wait_for("video.ingested", || count(&env, "video.ingested") == 1).await;
    assert!(!inbox.join(rel).exists());
    let sent = env.emit.sent();
    assert_eq!(
        sent[0].1.data["original_name"],
        "Lena M\u{fc}ller - Lied.mp4"
    );
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn send_failure_after_rename_is_resumed_once_with_same_event_id() {
    let env = env();
    env.emit.fail_next(1);
    let (tx, rx) = mpsc::channel(4);
    let handle = spawn_loop(&env, rx);
    tx.send(stable(&env, "a.mp4")).await.unwrap();

    wait_for("hash.requested", || count(&env, "hash.requested") == 1).await;
    assert_eq!(count(&env, "video.ingested"), 1);
    // Only one marker, so the retry resumed instead of ingesting again.
    let markers = fs::read_dir(env.dir.path().join("work")).unwrap().count();
    assert_eq!(markers, 1);
    assert!(env.health.lock().unwrap().is_none());
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn failure_before_rename_is_retried_later() {
    let env = env();
    // `work` is a file: creating `work/<id>` fails, also as root.
    fs::remove_dir(env.dir.path().join("work")).unwrap();
    fs::write(env.dir.path().join("work"), b"not a dir").unwrap();
    let (tx, rx) = mpsc::channel(4);
    let handle = spawn_loop(&env, rx);
    let file = stable(&env, "sub/b.mp4");
    let src = file.path.clone();
    tx.send(file).await.unwrap();

    wait_for("degraded", || {
        env.health
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|t| t.contains("warten auf erneuten Versuch"))
    })
    .await;
    assert!(src.exists());

    fs::remove_file(env.dir.path().join("work")).unwrap();
    fs::create_dir(env.dir.path().join("work")).unwrap();
    wait_for("hash.requested", || count(&env, "hash.requested") == 1).await;
    assert!(!src.exists());
    wait_for("degraded cleared", || env.health.lock().unwrap().is_none()).await;
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn closed_channel_without_shutdown_reports_watcher_failure() {
    let env = env();
    let (tx, rx) = mpsc::channel::<StableFile>(1);
    let handle = spawn_loop(&env, rx);
    drop(tx);
    wait_for("watcher degraded", || {
        env.health
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|t| t.contains("Inbox-Watcher ausgefallen"))
    })
    .await;
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn closed_channel_during_shutdown_is_not_a_failure() {
    let env = env();
    let (tx, rx) = mpsc::channel::<StableFile>(1);
    env.shutdown.cancel();
    let handle = spawn_loop(&env, rx);
    drop(tx);
    handle.await.unwrap();
    assert!(env.health.lock().unwrap().is_none());
}

#[test]
fn degraded_reasons_are_merged_and_cleared_individually() {
    let env = env();
    env.reasons.set("probe_defer", Some("A".into()));
    env.reasons.set("watcher", Some("B".into()));
    assert_eq!(env.health.lock().unwrap().as_deref(), Some("A; B"));
    env.reasons.set("probe_defer", None);
    assert_eq!(env.health.lock().unwrap().as_deref(), Some("B"));
    env.reasons.set("watcher", None);
    assert_eq!(env.reasons.text(), None);
    assert!(env.health.lock().unwrap().is_none());
}
