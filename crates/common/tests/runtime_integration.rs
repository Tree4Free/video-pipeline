//! Integrationstests der Service-Laufzeit gegen einen echten `nats-server` (Issue #84).

#[path = "support/nats_server.rs"]
mod nats_server;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use nats_server::NatsServer;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;
use vp_common::generated::{HashRequestedV1, ServiceName, ServicePauseV1, ServiceResumeV1};
use vp_common::message::Message;
use vp_common::nats::{
    ConsumerSpec, EventContext, HandlerError, MemoryProcessedStore, NatsConfig, Source,
    StreamSetup, get_or_create_consumer, run_consumer_gated,
};
use vp_common::runtime::{Runtime, RuntimeArgs, ServiceInfo};

const BASE: &str = "https://schemas.video-pipeline.invalid/";

macro_rules! server {
    () => {
        match NatsServer::start() {
            Some(s) => s,
            None => return,
        }
    };
}

fn schemas() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
}

fn read_json(rel: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(schemas().join(rel)).unwrap()).unwrap()
}

/// Validatoren für Umschlag und Heartbeat-Payload.
struct Validators {
    envelope: jsonschema::Validator,
    heartbeat: jsonschema::Validator,
}

fn validators() -> Validators {
    let mut registry = jsonschema::Registry::new();
    for rel in [
        "envelope.schema.json",
        "defs/ulid.schema.json",
        "defs/service-name.schema.json",
        "defs/encode-profile.schema.json",
    ] {
        registry = registry
            .add(format!("{BASE}{rel}"), read_json(rel))
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    let mut hb = read_json("events/service.heartbeat.v1.schema.json");
    hb["$id"] = format!("{BASE}events/service.heartbeat.v1.schema.json").into();
    Validators {
        envelope: jsonschema::options()
            .with_registry(&registry)
            .build(&json!({ "$ref": format!("{BASE}envelope.schema.json") }))
            .unwrap(),
        heartbeat: jsonschema::options()
            .with_registry(&registry)
            .build(&hb)
            .unwrap(),
    }
}

fn assert_valid(v: &jsonschema::Validator, value: &Value) {
    let errors: Vec<String> = v.iter_errors(value).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:#?}\n{value:#}");
}

fn info() -> ServiceInfo {
    ServiceInfo {
        service: ServiceName::Encoder,
        version: "0.0.0-test",
        commit: "unknown",
        stream_setup: StreamSetup::CreateOnly,
    }
}

fn args() -> RuntimeArgs {
    RuntimeArgs {
        storage_root: None,
        heartbeat_interval_s: 1,
        exit_with_parent: false,
        status_pipe: None,
    }
}

async fn start(server: &NatsServer, host: &str) -> Runtime {
    Runtime::start_with(
        info(),
        args(),
        NatsConfig::new(server.url(), "test"),
        Source::new("encoder", host).unwrap(),
    )
    .await
    .unwrap()
}

/// Abonnement auf alle Heartbeats; Roundtrip zum Server stellt sicher, dass es aktiv ist.
async fn heartbeats(server: &NatsServer) -> (async_nats::Client, async_nats::Subscriber) {
    let client = async_nats::connect(server.url()).await.unwrap();
    let sub = client.subscribe("vp.service.heartbeat").await.unwrap();
    async_nats::jetstream::new(client.clone())
        .query_account()
        .await
        .unwrap();
    (client, sub)
}

/// Nächster Heartbeat (Umschlag validiert), dessen `data` das Prädikat erfüllt.
async fn next_heartbeat(
    sub: &mut async_nats::Subscriber,
    timeout: Duration,
    mut pred: impl FnMut(&Value) -> bool,
) -> Value {
    let v = validators();
    tokio::time::timeout(timeout, async {
        loop {
            let msg = sub.next().await.expect("subscription ended");
            let env: Value = serde_json::from_slice(&msg.payload).unwrap();
            assert_valid(&v.envelope, &env);
            assert_valid(&v.heartbeat, &env["data"]);
            if pred(&env["data"]) {
                return env["data"].clone();
            }
        }
    })
    .await
    .expect("erwarteter Heartbeat blieb aus")
}

fn pause_cmd(service: &str, instance: Option<&str>) -> ServicePauseV1 {
    let mut v = json!({ "service": service, "requested_by": "tester", "reason": "test" });
    if let Some(i) = instance {
        v["instance"] = i.into();
    }
    serde_json::from_value(v).unwrap()
}

fn resume_cmd(service: &str, instance: Option<&str>) -> ServiceResumeV1 {
    let mut v = json!({ "service": service, "requested_by": "tester" });
    if let Some(i) = instance {
        v["instance"] = i.into();
    }
    serde_json::from_value(v).unwrap()
}

async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "Zeitüberschreitung: {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn heartbeat_sent_after_start() {
    let server = server!();
    let (_c, mut sub) = heartbeats(&server).await;
    let rt = start(&server, "macmini").await;
    // Intervall 1 s: innerhalb von 2 Intervallen muss ein Heartbeat da sein.
    let hb = next_heartbeat(&mut sub, Duration::from_secs(2), |_| true).await;
    assert_eq!(hb["service"], "encoder");
    assert_eq!(hb["instance"], "encoder@macmini");
    assert_eq!(hb["host"], "macmini");
    assert_eq!(hb["version"], "0.0.0-test");
    assert_eq!(hb["interval_s"], 1.0);
    rt.shutdown.cancel();
    rt.run_until_shutdown().await.unwrap();
}

#[tokio::test]
async fn pause_and_resume_change_status() {
    let server = server!();
    let (_c, mut sub) = heartbeats(&server).await;
    let rt = start(&server, "macmini").await;
    let gate = rt.pause_gate();
    next_heartbeat(&mut sub, Duration::from_secs(3), |d| {
        d["status"] == "running"
    })
    .await;

    // Andere Instanz, anderer Service: keine Wirkung.
    let ctx = EventContext::origin();
    rt.publisher
        .publish(&pause_cmd("encoder", Some("encoder@other")), &ctx)
        .await
        .unwrap();
    rt.publisher
        .publish(&pause_cmd("sorter", None), &ctx)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!gate.is_paused());

    // Ohne Instanz: gilt für alle Instanzen des Services.
    rt.publisher
        .publish(&pause_cmd("encoder", None), &ctx)
        .await
        .unwrap();
    next_heartbeat(&mut sub, Duration::from_secs(3), |d| {
        d["status"] == "paused"
    })
    .await;
    assert!(gate.is_paused());

    rt.publisher
        .publish(&resume_cmd("encoder", Some("encoder@macmini")), &ctx)
        .await
        .unwrap();
    next_heartbeat(&mut sub, Duration::from_secs(3), |d| {
        d["status"] == "running"
    })
    .await;
    assert!(!gate.is_paused());
    rt.shutdown.cancel();
    rt.run_until_shutdown().await.unwrap();
}

fn hash_job() -> HashRequestedV1 {
    let example = read_json("examples/hash.requested.v1.json");
    let mut data = example["data"].clone();
    data["video_id"] = Ulid::generate().to_string().into();
    serde_json::from_value(data).unwrap()
}

#[tokio::test]
async fn gated_consumer_stops_and_resumes() {
    let server = server!();
    let rt = start(&server, "macmini").await;
    let gate = rt.pause_gate();
    let spec = ConsumerSpec {
        ack_wait: Duration::from_secs(5),
        backoff: vec![],
        ..ConsumerSpec::work_queue("encoder-test", HashRequestedV1::SUBJECT)
    };
    let consumer = get_or_create_consumer(&rt.js, &spec).await.unwrap();

    let started = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let stop = CancellationToken::new();
    let task = {
        let (started, finished, release, stop) = (
            started.clone(),
            finished.clone(),
            release.clone(),
            stop.clone(),
        );
        tokio::spawn(async move {
            let store = MemoryProcessedStore::new(100);
            run_consumer_gated::<HashRequestedV1, _, _, _>(
                consumer,
                &store,
                move |_msg, _d| {
                    let (started, finished, release) =
                        (started.clone(), finished.clone(), release.clone());
                    async move {
                        started.fetch_add(1, Ordering::SeqCst);
                        release.notified().await;
                        finished.fetch_add(1, Ordering::SeqCst);
                        Ok::<(), HandlerError>(())
                    }
                },
                stop,
                1,
                gate,
            )
            .await
            .unwrap();
        })
    };

    let ctx = EventContext::origin();
    rt.publisher.publish(&hash_job(), &ctx).await.unwrap();
    eventually("erster Handler gestartet", || {
        started.load(Ordering::SeqCst) == 1
    })
    .await;

    // Pause, während der Handler läuft: er wird zu Ende geführt.
    let gate = rt.pause_gate();
    rt.publisher
        .publish(&pause_cmd("encoder", None), &ctx)
        .await
        .unwrap();
    eventually("pausiert", || gate.is_paused()).await;
    release.notify_one();
    eventually("erster Handler beendet", || {
        finished.load(Ordering::SeqCst) == 1
    })
    .await;

    // Während der Pause wird nichts Neues begonnen.
    rt.publisher.publish(&hash_job(), &ctx).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(started.load(Ordering::SeqCst), 1);

    // Nach Resume geht es weiter.
    rt.publisher
        .publish(&resume_cmd("encoder", None), &ctx)
        .await
        .unwrap();
    eventually("zweiter Handler gestartet", || {
        started.load(Ordering::SeqCst) == 2
    })
    .await;
    release.notify_one();
    eventually("zweiter Handler beendet", || {
        finished.load(Ordering::SeqCst) == 2
    })
    .await;

    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    rt.shutdown.cancel();
    rt.run_until_shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_sends_stopping() {
    let server = server!();
    let (_c, mut sub) = heartbeats(&server).await;
    let rt = start(&server, "macmini").await;
    next_heartbeat(&mut sub, Duration::from_secs(3), |d| {
        d["status"] == "running"
    })
    .await;
    rt.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), rt.run_until_shutdown())
        .await
        .expect("run_until_shutdown kehrt zurück")
        .unwrap();
    next_heartbeat(&mut sub, Duration::from_secs(2), |d| {
        d["status"] == "stopping"
    })
    .await;
}

/// Collects tracing events that report a NATS permissions violation.
#[derive(Clone, Default)]
struct ViolationLog(Arc<std::sync::Mutex<Vec<String>>>);

struct FieldText(String);

impl tracing::field::Visit for FieldText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!("{}={value:?} ", field.name()));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ViolationLog {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut text = FieldText(String::new());
        event.record(&mut text);
        // Only count events emitted by our own code; async-nats logs the same `-ERR` at
        // debug/info level as well, which would make the count depend on its internals.
        if event.metadata().target().starts_with("vp_common")
            && text.0.contains("Permissions Violation")
        {
            self.0.lock().unwrap().push(text.0);
        }
    }
}

const PROD_ENV: [(&str, &str); 8] = [
    ("VP_NATS_SYS_PASSWORD", "dev-sys"),
    ("VP_NATS_ADMIN_PASSWORD", "dev-admin"),
    ("VP_NATS_ANALYZER_PASSWORD", "dev-analyzer"),
    ("VP_NATS_HASH_WORKER_PASSWORD", "dev-hash-worker"),
    ("VP_NATS_MATCHER_PASSWORD", "dev-matcher"),
    ("VP_NATS_ENCODER_PASSWORD", "dev-encoder"),
    ("VP_NATS_SORTER_PASSWORD", "dev-sorter"),
    ("VP_NATS_CATALOG_PASSWORD", "dev-catalog"),
];

fn prod_server() -> Option<NatsServer> {
    let conf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/nats/nats.conf");
    NatsServer::start_with(Some(&conf), &PROD_ENV)
}

/// The detector must see a denied subscription, otherwise the test below proves nothing.
#[tokio::test(flavor = "current_thread")]
async fn violation_detector_sees_denied_subscription() {
    use tracing_subscriber::layer::SubscriberExt;
    let Some(server) = prod_server() else { return };
    let log = ViolationLog::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    let cfg = NatsConfig::new(server.url(), "catalog").with_credentials("catalog", "dev-catalog");
    tokio::time::timeout(Duration::from_secs(30), async {
        let client = vp_common::nats::connect(&cfg).await.unwrap();
        vp_common::nats::wait_connected(&client, Duration::from_secs(10))
            .await
            .expect("client did not connect");
        let _ = client.subscribe("vp.service.pause").await;
        tokio::time::timeout(Duration::from_secs(5), client.flush())
            .await
            .expect("flush timed out")
            .unwrap();
        // Poll until the violation shows up, then wait a grace period to catch duplicates.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while log.0.lock().unwrap().is_empty() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Never hold the lock across the assertion: the failure message would deadlock.
        let seen = log.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
    })
    .await
    .expect("test timed out");
}

/// Starting the runtime under the production NATS permissions must not trigger violations (#254).
#[tokio::test(flavor = "current_thread")]
async fn runtime_start_respects_production_permissions() {
    use tracing_subscriber::layer::SubscriberExt;
    let Some(server) = prod_server() else { return };
    let log = ViolationLog::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    let cases = [
        (ServiceName::Catalog, "catalog", "dev-catalog"),
        (ServiceName::Analyzer, "analyzer", "dev-analyzer"),
        (ServiceName::Encoder, "encoder", "dev-encoder"),
        (ServiceName::Sorter, "sorter", "dev-sorter"),
    ];
    for (service, user, password) in cases {
        let runtime = Runtime::start_with(
            ServiceInfo {
                service,
                version: "0.0.0-test",
                commit: "unknown",
                stream_setup: if service == ServiceName::Catalog {
                    StreamSetup::CreateOrUpdate
                } else {
                    StreamSetup::CreateOnly
                },
            },
            args(),
            NatsConfig::new(server.url(), user).with_credentials(user, password),
            Source::new(user, "test").unwrap(),
        )
        .await
        .unwrap();
        runtime.client.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let seen = log.0.lock().unwrap().clone();
        assert!(seen.is_empty(), "{service}: {seen:?}");
    }
}

/// `VP_STATUS_PIPE`: a published event shows up exactly once in the FIFO, with the envelope id
/// returned by `publish` (#303). Heartbeats of the running service are mirrored as well.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn status_pipe_mirrors_published_events() {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let server = server!();
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("status");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(&fifo)
        .unwrap();
    let mut a = args();
    a.status_pipe = Some(fifo.clone());
    let rt = Runtime::start_with(
        info(),
        a,
        NatsConfig::new(server.url(), "test"),
        Source::new("encoder", "pipe").unwrap(),
    )
    .await
    .unwrap();
    let env = rt
        .publisher
        .publish(&resume_cmd("sorter", None), &EventContext::origin())
        .await
        .unwrap();

    let mut buf = Vec::new();
    let mut lines: Vec<Value> = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !lines.iter().any(|l| l["subject"] == "vp.service.resume")
        || !lines.iter().any(|l| l["subject"] == "vp.service.heartbeat")
    {
        assert!(std::time::Instant::now() < deadline, "lines: {lines:?}");
        let mut chunk = [0u8; 4096];
        match reader.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => tokio::time::sleep(Duration::from_millis(20)).await,
        }
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            lines.push(serde_json::from_slice(&line).unwrap());
        }
    }
    let resumes: Vec<_> = lines
        .iter()
        .filter(|l| l["subject"] == "vp.service.resume")
        .collect();
    assert_eq!(resumes.len(), 1);
    assert_eq!(resumes[0]["event"]["id"], env.id.to_string());
    let v = validators();
    for l in &lines {
        assert_valid(&v.envelope, &l["event"]);
    }
    rt.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), rt.run_until_shutdown())
        .await
        .expect("run_until_shutdown returns")
        .unwrap();
}

/// After `run_until_shutdown` returns, the `stopping` heartbeat line is already in the FIFO and
/// the write end is closed (EOF), without any waiting for new data (#319).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn status_pipe_has_stopping_line_after_shutdown() {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let server = server!();
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("status");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(&fifo)
        .unwrap();
    let mut a = args();
    a.status_pipe = Some(fifo.clone());
    let rt = Runtime::start_with(
        info(),
        a,
        NatsConfig::new(server.url(), "test"),
        Source::new("encoder", "pipe-stop").unwrap(),
    )
    .await
    .unwrap();
    rt.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), rt.run_until_shutdown())
        .await
        .expect("run_until_shutdown returns")
        .unwrap();

    // The writer has ended: read until EOF, no polling for new data.
    let mut buf = Vec::new();
    loop {
        let mut chunk = [0u8; 4096];
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) => panic!("pipe not at EOF after shutdown: {e}"),
        }
    }
    let lines: Vec<Value> = buf
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_slice(l).unwrap())
        .collect();
    assert!(
        lines.iter().any(|l| l["subject"] == "vp.service.heartbeat"
            && l["event"]["data"]["status"] == "stopping"),
        "lines: {lines:?}"
    );
}
