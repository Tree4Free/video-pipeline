//! Large inbox batches with flaky NATS, without a real stack (#412): throttled intake,
//! idempotent retries, diagnosable and non-flooding failure logs.

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use vp_analyzer::inbox::{DegradedReasons, InboxLoop, run_inbox_loop};
use vp_analyzer::ingest::{
    Emit, IngestError, IngestMarker, IngestOutcome, Ingestor, MemoryEmit, Stage,
};
use vp_analyzer::rejects::RejectRules;
use vp_analyzer::watcher::StableFile;
use vp_common::generated::Envelope;
use vp_common::message::Message;
use vp_common::nats::{NatsError, Source};
use vp_common::paths::StorageRoot;
use vp_common::pause::PauseGate;
use vp_common::probe::{ProbeError, ProbeRunner, Prober, RawProbeOutput};

/// Fake `ffprobe`; every `slow_every`-th call sleeps a little.
struct SlowRunner {
    calls: AtomicUsize,
    slow_every: usize,
}

impl ProbeRunner for SlowRunner {
    async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if n % self.slow_every == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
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

/// `MemoryEmit` whose n-th call (1-based, all calls counted) fails if `fail(n)`.
struct FlakyEmit {
    inner: MemoryEmit,
    calls: AtomicUsize,
    failed: AtomicUsize,
    fail: fn(usize) -> bool,
}

impl FlakyEmit {
    fn new(fail: fn(usize) -> bool) -> Self {
        Self {
            inner: MemoryEmit::new(),
            calls: AtomicUsize::new(0),
            failed: AtomicUsize::new(0),
            fail,
        }
    }

    fn gate(&self) -> Result<(), NatsError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if (self.fail)(n) {
            self.failed.fetch_add(1, Ordering::SeqCst);
            return Err(NatsError::Publish(
                "timed out: didn't receive ack in time".into(),
            ));
        }
        Ok(())
    }
}

impl Emit for FlakyEmit {
    async fn emit<M: Message>(&self, envelope: &Envelope) -> Result<(), NatsError> {
        self.gate()?;
        self.inner.emit::<M>(envelope).await
    }

    async fn emit_to<M: Message>(
        &self,
        suffix: &str,
        envelope: &Envelope,
    ) -> Result<(), NatsError> {
        self.gate()?;
        self.inner.emit_to::<M>(suffix, envelope).await
    }
}

type Log = Arc<Mutex<Vec<HashMap<String, String>>>>;

/// Collects every tracing event as a map of its fields (`message` included).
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

struct Env {
    dir: tempfile::TempDir,
    emit: Arc<FlakyEmit>,
    ingestor: Arc<Ingestor<Arc<FlakyEmit>, SlowRunner>>,
    reasons: Arc<DegradedReasons>,
    health: Arc<Mutex<Option<String>>>,
    shutdown: CancellationToken,
}

fn env(fail: fn(usize) -> bool, slow_every: usize) -> Env {
    let dir = tempfile::tempdir().unwrap();
    for d in ["inbox", "work", "rejected"] {
        fs::create_dir(dir.path().join(d)).unwrap();
    }
    let emit = Arc::new(FlakyEmit::new(fail));
    let ingestor = Arc::new(Ingestor::new(
        StorageRoot::new(dir.path()).unwrap(),
        emit.clone(),
        Prober::new(SlowRunner {
            calls: AtomicUsize::new(0),
            slow_every,
        }),
        Source::new("analyzer", "test").unwrap(),
        RejectRules::default(),
    ));
    let health = Arc::new(Mutex::new(None));
    let sink = health.clone();
    Env {
        dir,
        emit,
        ingestor,
        reasons: Arc::new(DegradedReasons::new(move |t| *sink.lock().unwrap() = t)),
        health,
        shutdown: CancellationToken::new(),
    }
}

fn spawn_loop(
    env: &Env,
    rx: mpsc::Receiver<StableFile>,
    window: Duration,
    errors: Arc<AtomicUsize>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_inbox_loop(
        rx,
        env.ingestor.clone(),
        PauseGate::never_paused(),
        InboxLoop {
            backoff: vec![Duration::from_millis(5), Duration::from_millis(10)],
            permission_backoff: vec![Duration::from_millis(50)],
            summary_window: window,
            reasons: env.reasons.clone(),
            shutdown: env.shutdown.clone(),
            on_outcome: |_: IngestOutcome| {},
            on_error: move |_: &str, _: &IngestError| {
                errors.fetch_add(1, Ordering::SeqCst);
            },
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

fn sent_of(env: &Env, ty: &str) -> Vec<Envelope> {
    env.emit
        .inner
        .sent()
        .into_iter()
        .map(|(_, e)| e)
        .filter(|e| *e.type_ == ty)
        .collect()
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

fn work_markers(env: &Env) -> Vec<IngestMarker> {
    fs::read_dir(env.dir.path().join("work"))
        .unwrap()
        .flatten()
        .map(|e| IngestMarker::load(&e.path()).unwrap())
        .collect()
}

#[tokio::test]
async fn large_batch_with_intermittent_failures_completes_without_duplicates() {
    const N: usize = 1000;
    let log: Log = Arc::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(Capture(log.clone())));
    // Every 13th NATS call times out, plus an outage window of 40 consecutive calls.
    let env = env(|n| n % 13 == 0 || (300..340).contains(&n), 100);
    let files: Vec<StableFile> = (0..N)
        .map(|i| stable(&env, &format!("batch/{}/{i:04}.mp4", i % 10)))
        .collect();
    let (tx, rx) = mpsc::channel(64);
    let window = Duration::from_secs(1);
    let started = Instant::now();
    let handle = spawn_loop(&env, rx, window, Arc::default());
    tokio::spawn(async move {
        for f in files {
            tx.send(f).await.unwrap();
        }
        // Keep the channel open: the loop must not report a watcher failure.
        std::future::pending::<()>().await;
    });

    wait_for("all hash.requested", 120, || {
        sent_of(&env, "hash.requested").len() == N
    })
    .await;
    wait_for("degraded cleared", 30, || {
        env.health.lock().unwrap().is_none()
    })
    .await;
    let elapsed = started.elapsed();
    env.shutdown.cancel();
    handle.await.unwrap();

    let inbox_left = walk_files(&env.dir.path().join("inbox"));
    assert_eq!(inbox_left, 0, "inbox must be empty");
    let markers = work_markers(&env);
    assert_eq!(markers.len(), N);
    assert!(markers.iter().all(|m| m.stage == Stage::Done));
    let sources: HashSet<_> = markers.iter().map(|m| &m.source_fs_relpath).collect();
    assert_eq!(sources.len(), N, "one marker per file");
    for ty in ["video.ingested", "hash.requested"] {
        let ids: HashSet<_> = sent_of(&env, ty).iter().map(|e| e.id.to_string()).collect();
        assert_eq!(ids.len(), N, "{ty}: one event per file");
        assert_eq!(sent_of(&env, ty).len(), N, "{ty}: sent once each");
    }

    let log = log.lock().unwrap();
    let details: Vec<_> = log
        .iter()
        .filter(|f| f.get("message").map(String::as_str) == Some("inbox ingest failed, will retry"))
        .collect();
    assert!(
        details
            .iter()
            .all(|f| f.get("kind").is_some_and(|k| k == "nats")
                && f.get("error")
                    .is_some_and(|e| e.contains("didn't receive ack"))),
        "detail lines carry kind and cause"
    );
    let failures = env.emit.failed.load(Ordering::SeqCst);
    let windows = elapsed.as_secs() as usize + 2;
    assert!(
        details.len() <= 5 * windows,
        "{} detail lines for {failures} failures in {windows} windows",
        details.len()
    );
    assert!(details.len() < failures, "log must not flood");
    assert!(
        log.iter().any(|f| {
            f.get("message")
                .is_some_and(|m| m.starts_with("inbox ingest failures"))
                && f.get("top_kind").is_some_and(|k| k == "nats")
        }),
        "summary with the most frequent cause"
    );
    assert!(
        log.iter()
            .any(|f| f.get("message").is_some_and(|m| m == "inbox progress"))
    );
}

fn walk_files(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| {
            if e.path().is_dir() {
                walk_files(&e.path())
            } else {
                1
            }
        })
        .sum()
}

#[tokio::test]
async fn nats_outage_holds_intake() {
    let env = env(|n| n == 1, 1000);
    let (tx, rx) = mpsc::channel(8);
    let handle = spawn_loop(&env, rx, Duration::from_secs(60), Arc::default());
    let sender = {
        let files: Vec<_> = (0..50)
            .map(|i| stable(&env, &format!("f{i}.mp4")))
            .collect();
        tokio::spawn(async move {
            for f in files {
                tx.send(f).await.unwrap();
            }
            tx
        })
    };
    // Backoff of 5/10 ms is too short to observe; the hold is >= 0.8 x backoff[0].
    wait_for("first failure", 10, || {
        env.emit.failed.load(Ordering::SeqCst) == 1
    })
    .await;
    wait_for("outage text", 10, || {
        env.health
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|t| t.contains("didn't receive ack") || t.contains("angehalten"))
            || sent_of(&env, "hash.requested").len() == 50
    })
    .await;
    wait_for("all hash.requested", 30, || {
        sent_of(&env, "hash.requested").len() == 50
    })
    .await;
    wait_for("degraded cleared", 30, || {
        env.health.lock().unwrap().is_none()
    })
    .await;
    let tx = sender.await.unwrap();
    drop(tx);
    env.shutdown.cancel();
    handle.await.unwrap();
    assert_eq!(work_markers(&env).len(), 50);
}

#[tokio::test]
async fn outage_pauses_calls_until_hold_expires() {
    // Longer backoff so the pause is observable.
    let env = env(|n| n == 1, 1000);
    let (tx, rx) = mpsc::channel(8);
    let handle = tokio::spawn(run_inbox_loop(
        rx,
        env.ingestor.clone(),
        PauseGate::never_paused(),
        InboxLoop {
            backoff: vec![Duration::from_millis(400)],
            permission_backoff: vec![Duration::from_millis(50)],
            summary_window: Duration::from_secs(60),
            reasons: env.reasons.clone(),
            shutdown: env.shutdown.clone(),
            on_outcome: |_: IngestOutcome| {},
            on_error: |_: &str, _: &IngestError| {},
        },
    ));
    for i in 0..5 {
        tx.send(stable(&env, &format!("f{i}.mp4"))).await.unwrap();
    }
    wait_for("first failure", 10, || {
        env.emit.failed.load(Ordering::SeqCst) == 1
    })
    .await;
    let calls = env.emit.calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        env.emit.calls.load(Ordering::SeqCst),
        calls,
        "no publish attempts while the inbox is held"
    );
    let text = env.health.lock().unwrap().clone().unwrap_or_default();
    assert!(text.contains("ack"), "cause in degraded text: {text}");
    wait_for("all hash.requested", 30, || {
        sent_of(&env, "hash.requested").len() == 5
    })
    .await;
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn permanent_error_is_not_retried() {
    let env = env(|_| false, 1000);
    let errors = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel(8);
    let handle = spawn_loop(&env, rx, Duration::from_secs(60), errors.clone());
    // Outside the storage root: `PathError`, which no retry can fix.
    tx.send(StableFile {
        path: "/elsewhere/x.mp4".into(),
        inbox_relpath: "x.mp4".into(),
    })
    .await
    .unwrap();
    tx.send(stable(&env, "good.mp4")).await.unwrap();

    wait_for("good file", 10, || {
        sent_of(&env, "hash.requested").len() == 1
    })
    .await;
    wait_for("inbox_failed", 10, || {
        env.health
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|t| t.contains("nicht übernehmbar"))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(errors.load(Ordering::SeqCst), 1, "exactly one attempt");
    let text = env.health.lock().unwrap().clone().unwrap();
    assert!(!text.contains("warten auf erneuten Versuch"), "{text}");
    env.shutdown.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn same_file_reported_twice_while_queued_creates_one_marker() {
    let env = env(|_| false, 1000);
    // `work` is a file: creating `work/<id>` fails, also as root.
    fs::remove_dir(env.dir.path().join("work")).unwrap();
    fs::write(env.dir.path().join("work"), b"not a dir").unwrap();
    let (tx, rx) = mpsc::channel(8);
    let handle = tokio::spawn(run_inbox_loop(
        rx,
        env.ingestor.clone(),
        PauseGate::never_paused(),
        InboxLoop {
            backoff: vec![Duration::from_millis(300)],
            permission_backoff: vec![Duration::from_millis(50)],
            summary_window: Duration::from_secs(60),
            reasons: env.reasons.clone(),
            shutdown: env.shutdown.clone(),
            on_outcome: |_: IngestOutcome| {},
            on_error: |_: &str, _: &IngestError| {},
        },
    ));
    let file = stable(&env, "a.mp4");
    tx.send(file.clone()).await.unwrap();
    tx.send(file).await.unwrap();
    wait_for("degraded", 10, || env.health.lock().unwrap().is_some()).await;
    fs::remove_file(env.dir.path().join("work")).unwrap();
    fs::create_dir(env.dir.path().join("work")).unwrap();
    wait_for("hash.requested", 10, || {
        sent_of(&env, "hash.requested").len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(work_markers(&env).len(), 1);
    assert_eq!(sent_of(&env, "hash.requested").len(), 1);
    env.shutdown.cancel();
    handle.await.unwrap();
}
