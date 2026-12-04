//! `EPERM`/`EACCES` in the inbox ingest (#418): diagnosed once per folder, own `degraded`
//! reason, endless retry with its own backoff, recovery without restart.
//!
//! Errors are injected through [`FsOps`], so the tests behave the same as root and non-root;
//! only the real-chmod probe needs a non-root user.

use std::collections::HashMap;
use std::fmt::Debug;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use vp_analyzer::inbox::{DegradedReasons, InboxLoop, run_inbox_loop};
use vp_analyzer::ingest::{
    Begun, FsOps, IngestError, IngestInput, IngestMarker, IngestOutcome, Ingestor, MemoryEmit,
    Stage, StdFs,
};
use vp_analyzer::rejects::RejectRules;
use vp_analyzer::watcher::StableFile;
use vp_common::nats::Source;
use vp_common::paths::StorageRoot;
use vp_common::pause::PauseGate;
use vp_common::probe::{ProbeError, ProbeRunner, Prober, RawProbeOutput};

struct OkRunner;

impl ProbeRunner for OkRunner {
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

/// Fails `rename` for sources below `denied_dir` and `create_dir_all` altogether while the
/// matching switch is set.
struct DenyFs {
    denied_dir: PathBuf,
    errno: i32,
    deny_rename: AtomicBool,
    deny_create: AtomicBool,
}

impl DenyFs {
    fn new(denied_dir: PathBuf, errno: i32) -> Arc<Self> {
        Arc::new(Self {
            denied_dir,
            errno,
            deny_rename: AtomicBool::new(false),
            deny_create: AtomicBool::new(false),
        })
    }
}

impl FsOps for DenyFs {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        if self.deny_rename.load(Ordering::SeqCst) && from.starts_with(&self.denied_dir) {
            return Err(io::Error::from_raw_os_error(self.errno));
        }
        StdFs.rename(from, to)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        if self.deny_create.load(Ordering::SeqCst) {
            return Err(io::Error::from_raw_os_error(self.errno));
        }
        StdFs.create_dir_all(path)
    }
}

type Log = Arc<Mutex<Vec<HashMap<String, String>>>>;
struct Capture(Log);

#[derive(Default)]
struct Fields(HashMap<String, String>);

impl Visit for Fields {
    fn record_str(&mut self, f: &Field, v: &str) {
        self.0.insert(f.name().into(), v.into());
    }
    fn record_debug(&mut self, f: &Field, v: &dyn Debug) {
        self.0.insert(f.name().into(), format!("{v:?}"));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Capture {
    fn on_event(&self, ev: &tracing::Event<'_>, _: Context<'_, S>) {
        let mut f = Fields::default();
        ev.record(&mut f);
        self.0.lock().unwrap().push(f.0);
    }
}

fn lines(log: &Log, message: &str) -> Vec<HashMap<String, String>> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|l| l.get("message").is_some_and(|m| m == message))
        .cloned()
        .collect()
}

struct Env {
    dir: tempfile::TempDir,
    emit: Arc<MemoryEmit>,
    ingestor: Arc<Ingestor<Arc<MemoryEmit>, OkRunner>>,
    fs: Arc<DenyFs>,
    reasons: Arc<DegradedReasons>,
    health: Arc<Mutex<Option<String>>>,
    shutdown: CancellationToken,
}

fn env(errno: i32) -> Env {
    let dir = tempfile::tempdir().unwrap();
    for d in ["inbox/macdir", "work", "rejected"] {
        fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    let fs = DenyFs::new(dir.path().join("inbox/macdir"), errno);
    let emit = Arc::new(MemoryEmit::new());
    let ingestor = Arc::new(
        Ingestor::new(
            StorageRoot::new(dir.path()).unwrap(),
            emit.clone(),
            Prober::new(OkRunner),
            Source::new("analyzer", "test").unwrap(),
            RejectRules::default(),
        )
        .with_fs(fs.clone()),
    );
    let health = Arc::new(Mutex::new(None));
    let sink = health.clone();
    Env {
        dir,
        emit,
        ingestor,
        fs,
        reasons: Arc::new(DegradedReasons::new(move |t| *sink.lock().unwrap() = t)),
        health,
        shutdown: CancellationToken::new(),
    }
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

fn hash_requested(env: &Env) -> usize {
    env.emit
        .sent()
        .iter()
        .filter(|(_, e)| *e.type_ == "hash.requested")
        .count()
}

async fn wait_for(what: &str, secs: u64, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < Duration::from_secs(secs),
            "timeout waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn spawn_loop(env: &Env, rx: mpsc::Receiver<StableFile>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_inbox_loop(
        rx,
        env.ingestor.clone(),
        PauseGate::never_paused(),
        InboxLoop {
            backoff: vec![Duration::from_millis(5)],
            permission_backoff: vec![Duration::from_millis(50), Duration::from_millis(100)],
            summary_window: Duration::from_secs(60),
            reasons: env.reasons.clone(),
            shutdown: env.shutdown.clone(),
            on_outcome: |_: IngestOutcome| {},
            on_error: |_: &str, _: &IngestError| {},
        },
    ))
}

fn markers(env: &Env) -> Vec<IngestMarker> {
    fs::read_dir(env.dir.path().join("work"))
        .unwrap()
        .flatten()
        .map(|e| IngestMarker::load(&e.path()).unwrap())
        .collect()
}

#[tokio::test]
async fn eperm_is_diagnosed_throttled_and_recovers() {
    let log: Log = Arc::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(Capture(log.clone())));
    let env = env(1);
    // The real mode shows up in the diagnosis (as root only the hint differs).
    fs::set_permissions(
        env.dir.path().join("inbox/macdir"),
        fs::Permissions::from_mode(0o2755),
    )
    .unwrap();
    env.fs.deny_rename.store(true, Ordering::SeqCst);
    let mut files: Vec<StableFile> = (0..5)
        .map(|i| stable(&env, &format!("macdir/{i}.mp4")))
        .collect();
    files.push(stable(&env, "direct.mp4"));
    let (tx, rx) = mpsc::channel(16);
    let handle = spawn_loop(&env, rx);
    for f in files {
        tx.send(f).await.unwrap();
    }

    wait_for("direct file", 10, || hash_requested(&env) == 1).await;
    wait_for("degraded reason", 10, || {
        env.reasons
            .text()
            .is_some_and(|t| t.contains("wegen fehlender Rechte"))
    })
    .await;
    // Several retries per file happen in this time, but only one log line.
    tokio::time::sleep(Duration::from_millis(700)).await;

    assert_eq!(hash_requested(&env), 1, "blocked files stay in the inbox");
    for i in 0..5 {
        assert!(
            env.dir
                .path()
                .join(format!("inbox/macdir/{i}.mp4"))
                .exists(),
            "{i} must not move"
        );
    }
    let blocked = lines(&log, "inbox ingest blocked by file permissions");
    assert_eq!(blocked.len(), 1, "one line per folder/cause: {blocked:?}");
    let l = &blocked[0];
    assert_eq!(l["op"], "rename_to_work");
    assert!(l["from"].contains("macdir") && l["to"].contains("work/"));
    assert_eq!(l["errno"], "1");
    assert_eq!(l["parent_mode"], "2755");
    assert!(!l["process_uid"].is_empty() && !l["hint"].is_empty());
    assert!(lines(&log, "inbox ingest failed, will retry").is_empty());

    let text = env.reasons.text().unwrap();
    for needle in [
        "macdir",
        "rename_to_work",
        "Modus",
        "Hinweis",
        "5 Inbox-Datei",
    ] {
        assert!(text.contains(needle), "{needle} missing in {text}");
    }
    assert!(!text.contains("warten auf erneuten Versuch"), "{text}");

    // One marker per file, still in `Created`.
    let ms = markers(&env);
    assert_eq!(ms.iter().filter(|m| m.stage == Stage::Created).count(), 5);

    // "Permissions fixed": no restart, the remaining files get through on their own.
    env.fs.deny_rename.store(false, Ordering::SeqCst);
    wait_for("all files", 5, || hash_requested(&env) == 6).await;
    wait_for("degraded cleared", 5, || {
        env.health.lock().unwrap().is_none()
    })
    .await;
    assert_eq!(lines(&log, "inbox permission problem resolved").len(), 1);
    assert_eq!(markers(&env).len(), 6, "no second marker per file");
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn eacces_from_create_dir_is_diagnosed() {
    let log: Log = Arc::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(Capture(log.clone())));
    let env = env(13);
    env.fs.deny_create.store(true, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel(4);
    let handle = spawn_loop(&env, rx);
    tx.send(stable(&env, "a.mp4")).await.unwrap();
    wait_for("blocked line", 10, || {
        !lines(&log, "inbox ingest blocked by file permissions").is_empty()
    })
    .await;
    let l = &lines(&log, "inbox ingest blocked by file permissions")[0];
    assert_eq!(l["op"], "create_dir");
    assert_eq!(l["errno"], "13");
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn real_readonly_dir_yields_permission_error() {
    if rustix::process::geteuid().is_root() {
        eprintln!("skipped: root ignores directory permissions");
        return;
    }
    let env = env(1);
    let file = stable(&env, "macdir/a.mp4");
    let dir = env.dir.path().join("inbox/macdir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    // Plain `StdFs`: the kernel decides.
    let ingestor = Ingestor::new(
        StorageRoot::new(env.dir.path()).unwrap(),
        env.emit.clone(),
        Prober::new(OkRunner),
        Source::new("analyzer", "test").unwrap(),
        RejectRules::default(),
    );
    let begun = ingestor.begin(IngestInput::Inbox(file)).await.unwrap();
    let Begun::Started { video_id } = begun else {
        panic!("expected a marker");
    };
    let err = ingestor.resume_one(&video_id).await.unwrap_err();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let p = err.permission().expect("permission error");
    assert_eq!(p.errno, Some(13));
    assert!(p.to_string().contains("Modus 0555"), "{p}");
}
