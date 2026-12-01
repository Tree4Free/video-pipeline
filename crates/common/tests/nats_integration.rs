//! Integrationstests der NATS-Schicht gegen einen echten `nats-server` (Issue #9).

#[path = "support/nats_server.rs"]
mod nats_server;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_nats::jetstream::{self, stream::Config as StreamConfig};
use nats_server::NatsServer;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use ulid::Ulid;
use vp_common::generated::{HashRequestedV1, ServiceHeartbeatV1, VideoProbedV1};
use vp_common::message::Message;
use vp_common::nats::{
    ConsumerSpec, Delivery, EventContext, HandlerError, Incoming, MemoryProcessedStore, NatsConfig,
    NatsError, ProcessedStore, Publisher, Source, StreamSetup, connect, ensure_streams,
    get_or_create_consumer, run_consumer, run_consumer_with, stream_configs, wait_connected,
};

macro_rules! server {
    () => {
        match NatsServer::start() {
            Some(s) => s,
            None => return,
        }
    };
}

struct Env {
    publisher: Publisher,
    js: jetstream::Context,
}

async fn env(server: &NatsServer) -> Env {
    let client = connect(&NatsConfig::new(server.url(), "test"))
        .await
        .unwrap();
    wait_connected(&client, Duration::from_secs(10))
        .await
        .unwrap();
    let js = jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOnly).await.unwrap();
    let publisher = Publisher::new(client, Source::new("analyzer", "test").unwrap());
    Env { publisher, js }
}

fn example(name: &str) -> serde_json::Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/examples")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn probed() -> VideoProbedV1 {
    let mut data = example("video.probed.v1.json")["data"].clone();
    data["video_id"] = Ulid::generate().to_string().into();
    serde_json::from_value(data).unwrap()
}

fn hash_job() -> HashRequestedV1 {
    let mut data = example("hash.requested.v1.json")["data"].clone();
    data["video_id"] = Ulid::generate().to_string().into();
    serde_json::from_value(data).unwrap()
}

fn spec_for(base: ConsumerSpec) -> ConsumerSpec {
    ConsumerSpec {
        ack_wait: Duration::from_secs(1),
        backoff: vec![],
        max_deliver: 5,
        ..base
    }
}

type Log = Arc<Mutex<Vec<String>>>;

async fn eventually(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !cond() {
        assert!(Instant::now() < deadline, "Timeout: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Store, der nie etwas wiedererkennt – um die Zustellung selbst zu prüfen.
struct NoStore;
impl ProcessedStore for NoStore {
    async fn is_processed(&self, _: &vp_common::generated::Ulid) -> Result<bool, NatsError> {
        Ok(false)
    }
    async fn mark_processed(&self, _: &vp_common::generated::Ulid) -> Result<(), NatsError> {
        Ok(())
    }
}

async fn spawn_probed_consumer<H, Fut>(
    js: &jetstream::Context,
    spec: ConsumerSpec,
    handler: H,
    token: CancellationToken,
) -> JoinHandle<()>
where
    H: Fn(Incoming<VideoProbedV1>, Delivery) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<(), HandlerError>> + Send + 'static,
{
    let consumer = get_or_create_consumer(js, &spec).await.unwrap();
    tokio::spawn(async move {
        let store = MemoryProcessedStore::default();
        run_consumer(consumer, &store, handler, token)
            .await
            .unwrap();
    })
}

#[tokio::test]
async fn ensure_streams_idempotent() {
    let server = server!();
    let e = env(&server).await;
    ensure_streams(&e.js, StreamSetup::CreateOnly)
        .await
        .unwrap();
    ensure_streams(&e.js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    for cfg in stream_configs() {
        assert!(e.js.get_stream(&cfg.name).await.is_ok(), "{}", cfg.name);
    }
}

#[tokio::test]
async fn create_only_does_not_update() {
    let server = server!();
    let e = env(&server).await;
    let mut cfg: StreamConfig = stream_configs()
        .into_iter()
        .find(|c| c.name == "VP_HASH")
        .unwrap();
    cfg.max_bytes = 5_000_000;
    e.js.update_stream(cfg).await.unwrap();

    ensure_streams(&e.js, StreamSetup::CreateOnly)
        .await
        .unwrap();
    let mut s = e.js.get_stream("VP_HASH").await.unwrap();
    assert_eq!(s.info().await.unwrap().config.max_bytes, 5_000_000);

    ensure_streams(&e.js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    assert_eq!(s.info().await.unwrap().config.max_bytes, 1_073_741_824);
}

#[tokio::test]
async fn publish_dedupes_by_msg_id() {
    let server = server!();
    let e = env(&server).await;
    let env1 = e
        .publisher
        .publish(&probed(), &EventContext::origin())
        .await
        .unwrap();
    e.publisher.republish::<VideoProbedV1>(&env1).await.unwrap();
    let mut stream = e.js.get_stream("VP_EVENTS").await.unwrap();
    assert_eq!(stream.info().await.unwrap().state.messages, 1);
}

#[tokio::test]
async fn core_publish_for_non_persistent() {
    let server = server!();
    let e = env(&server).await;
    let client = connect(&NatsConfig::new(server.url(), "sub"))
        .await
        .unwrap();
    wait_connected(&client, Duration::from_secs(10))
        .await
        .unwrap();
    let mut sub = client.subscribe(ServiceHeartbeatV1::SUBJECT).await.unwrap();
    // `flush` leert nur den Sendepuffer; erst eine Antwort des Servers beweist, dass das SUB
    // registriert ist, bevor der andere Client veröffentlicht.
    jetstream::new(client.clone())
        .query_account()
        .await
        .unwrap();
    let hb: ServiceHeartbeatV1 =
        serde_json::from_value(example("service.heartbeat.v1.json")["data"].clone()).unwrap();
    let sent = e
        .publisher
        .publish(&hb, &EventContext::origin())
        .await
        .unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(5), futures::StreamExt::next(&mut sub))
        .await
        .unwrap()
        .unwrap();
    let got: vp_common::generated::Envelope = serde_json::from_slice(&msg.payload).unwrap();
    assert_eq!(got.id, sent.id);
    let mut stream = e.js.get_stream("VP_EVENTS").await.unwrap();
    assert_eq!(stream.info().await.unwrap().state.messages, 0);
}

#[tokio::test]
async fn restart_resumes_at_first_unacked() {
    let server = server!();
    let e = env(&server).await;
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(
            e.publisher
                .publish(&probed(), &EventContext::origin())
                .await
                .unwrap()
                .id,
        );
    }
    let spec = spec_for(ConsumerSpec::durable("analyzer", VideoProbedV1::SUBJECT));

    // Erster Lauf: 2 Events fertig, das dritte hängt und wird ohne Ack abgebrochen.
    let first: Log = Arc::default();
    let log = first.clone();
    let token = CancellationToken::new();
    let task = spawn_probed_consumer(
        &e.js,
        spec.clone(),
        move |inc, _| {
            let log = log.clone();
            async move {
                let n = {
                    let mut l = log.lock().unwrap();
                    l.push(inc.envelope.id.to_string());
                    l.len()
                };
                if n >= 3 {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        },
        token,
    )
    .await;
    eventually("3 Events gesehen", Duration::from_secs(10), || {
        first.lock().unwrap().len() == 3
    })
    .await;
    task.abort();
    let _ = task.await;

    // Zweiter Lauf, gleicher Consumer-Name: setzt beim ersten unbestätigten Event fort.
    let second: Log = Arc::default();
    let log = second.clone();
    let token = CancellationToken::new();
    let task = spawn_probed_consumer(
        &e.js,
        spec,
        move |inc, _| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push(inc.envelope.id.to_string());
                Ok(())
            }
        },
        token.clone(),
    )
    .await;
    eventually("3 weitere Events", Duration::from_secs(15), || {
        second.lock().unwrap().len() == 3
    })
    .await;
    token.cancel();
    task.await.unwrap();

    let expected: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    assert_eq!(first.lock().unwrap()[..2], expected[..2]);
    // Das unbestätigte Event kommt nach Ablauf von ack_wait, ggf. nach den noch nie
    // zugestellten – die Reihenfolge ist nicht garantiert, nur Vollständigkeit.
    let mut resumed = second.lock().unwrap().clone();
    resumed.sort();
    let mut rest = expected[2..].to_vec();
    rest.sort();
    assert_eq!(resumed, rest);
}

#[tokio::test]
async fn duplicate_delivery_processed_once() {
    let server = server!();
    let e = env(&server).await;
    let sent = e
        .publisher
        .publish(&probed(), &EventContext::origin())
        .await
        .unwrap();
    // Gleiches Event ein zweites Mal im Stream (anderes Nats-Msg-Id, etwa nach Ablauf des Fensters).
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Nats-Msg-Id", "anderer-schluessel");
    e.js.publish_with_headers(
        VideoProbedV1::SUBJECT,
        headers,
        serde_json::to_vec(&sent).unwrap().into(),
    )
    .await
    .unwrap()
    .await
    .unwrap();
    let marker = e
        .publisher
        .publish(&probed(), &EventContext::origin())
        .await
        .unwrap();

    let seen: Log = Arc::default();
    let log = seen.clone();
    let token = CancellationToken::new();
    let spec = spec_for(ConsumerSpec::durable("analyzer", VideoProbedV1::SUBJECT));
    let task = spawn_probed_consumer(
        &e.js,
        spec,
        move |inc, _| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push(inc.envelope.id.to_string());
                Ok(())
            }
        },
        token.clone(),
    )
    .await;
    let marker_id = marker.id.to_string();
    eventually("Marker verarbeitet", Duration::from_secs(10), || {
        seen.lock().unwrap().contains(&marker_id)
    })
    .await;
    token.cancel();
    task.await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.iter().filter(|i| **i == sent.id.to_string()).count(),
        1
    );
    assert_eq!(seen.len(), 2);
}

#[tokio::test]
async fn retry_redelivers_with_backoff() {
    let server = server!();
    let e = env(&server).await;
    e.publisher
        .publish(&probed(), &EventContext::origin())
        .await
        .unwrap();
    let attempts: Arc<Mutex<Vec<(u64, Instant)>>> = Arc::default();
    let log = attempts.clone();
    let spec = ConsumerSpec {
        ack_wait: Duration::from_secs(5),
        backoff: vec![Duration::from_millis(300), Duration::from_millis(600)],
        max_deliver: 5,
        ..ConsumerSpec::durable("analyzer", VideoProbedV1::SUBJECT)
    };
    let token = CancellationToken::new();
    let task = spawn_probed_consumer(
        &e.js,
        spec,
        move |_, d| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push((d.attempt(), Instant::now()));
                if d.attempt() < 3 {
                    Err(HandlerError::Retry("noch nicht".into()))
                } else {
                    Ok(())
                }
            }
        },
        token.clone(),
    )
    .await;
    eventually("3 Versuche", Duration::from_secs(15), || {
        attempts.lock().unwrap().len() == 3
    })
    .await;
    token.cancel();
    task.await.unwrap();
    let a = attempts.lock().unwrap();
    assert_eq!(a.iter().map(|x| x.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(a[1].1 - a[0].1 >= Duration::from_millis(280));
    assert!(a[2].1 - a[1].1 >= Duration::from_millis(580));
}

#[tokio::test]
async fn permanent_error_terminates() {
    let server = server!();
    let e = env(&server).await;
    e.publisher
        .publish(&probed(), &EventContext::origin())
        .await
        .unwrap();
    let calls: Log = Arc::default();
    let log = calls.clone();
    let token = CancellationToken::new();
    let spec = spec_for(ConsumerSpec::durable("analyzer", VideoProbedV1::SUBJECT));
    let task = spawn_probed_consumer(
        &e.js,
        spec,
        move |_, _| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push("x".into());
                Err(HandlerError::Permanent("kaputt".into()))
            }
        },
        token.clone(),
    )
    .await;
    eventually("erster Aufruf", Duration::from_secs(10), || {
        !calls.lock().unwrap().is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(2500)).await; // > 2 × ack_wait
    token.cancel();
    task.await.unwrap();
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn work_queue_distributes_between_two_consumers() {
    let server = server!();
    let e = env(&server).await;
    let mut sent = Vec::new();
    for _ in 0..10 {
        sent.push(
            e.publisher
                .publish(&hash_job(), &EventContext::origin())
                .await
                .unwrap()
                .id,
        );
    }
    let spec = spec_for(ConsumerSpec::work_queue(
        "hash-worker",
        HashRequestedV1::SUBJECT,
    ));
    let done: Arc<Mutex<Vec<(usize, String)>>> = Arc::default();
    let token = CancellationToken::new();
    let mut tasks = Vec::new();
    for worker in 0..2 {
        let consumer = get_or_create_consumer(&e.js, &spec).await.unwrap();
        let (done, token) = (done.clone(), token.clone());
        tasks.push(tokio::spawn(async move {
            let store = MemoryProcessedStore::default();
            run_consumer::<HashRequestedV1, _, _, _>(
                consumer,
                &store,
                move |inc, _| {
                    let done = done.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        done.lock()
                            .unwrap()
                            .push((worker, inc.envelope.id.to_string()));
                        Ok(())
                    }
                },
                token,
            )
            .await
            .unwrap();
        }));
    }
    eventually("10 Jobs", Duration::from_secs(20), || {
        done.lock().unwrap().len() >= 10
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    token.cancel();
    for t in tasks {
        t.await.unwrap();
    }
    let done = done.lock().unwrap();
    let mut ids: Vec<&String> = done.iter().map(|d| &d.1).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(done.len(), 10, "jeder Job genau einmal");
    assert_eq!(ids.len(), 10);
    for worker in 0..2 {
        assert!(
            done.iter().any(|d| d.0 == worker),
            "Worker {worker} ohne Job"
        );
    }
}

#[tokio::test]
async fn unacked_job_redelivered_after_ack_wait() {
    let server = server!();
    let e = env(&server).await;
    e.publisher
        .publish(&hash_job(), &EventContext::origin())
        .await
        .unwrap();
    let spec = spec_for(ConsumerSpec::work_queue(
        "hash-worker",
        HashRequestedV1::SUBJECT,
    ));
    let consumer = get_or_create_consumer(&e.js, &spec).await.unwrap();

    // Ein Worker holt den Job und stirbt, ohne zu bestätigen.
    let mut batch = consumer.fetch().max_messages(1).messages().await.unwrap();
    let held = futures::StreamExt::next(&mut batch).await.unwrap().unwrap();
    let t0 = Instant::now();

    let attempts: Arc<Mutex<Vec<(u64, Duration)>>> = Arc::default();
    let log = attempts.clone();
    let token = CancellationToken::new();
    let t = token.clone();
    let consumer2 = get_or_create_consumer(&e.js, &spec).await.unwrap();
    let task = tokio::spawn(async move {
        let store = MemoryProcessedStore::default();
        run_consumer::<HashRequestedV1, _, _, _>(
            consumer2,
            &store,
            move |_, d| {
                let log = log.clone();
                async move {
                    log.lock().unwrap().push((d.attempt(), t0.elapsed()));
                    Ok(())
                }
            },
            t,
        )
        .await
        .unwrap();
    });
    eventually("Neuzustellung", Duration::from_secs(10), || {
        !attempts.lock().unwrap().is_empty()
    })
    .await;
    token.cancel();
    task.await.unwrap();
    drop(held);
    let a = attempts.lock().unwrap();
    assert_eq!(a[0].0, 2);
    assert!(
        a[0].1 >= Duration::from_millis(900),
        "nach ack_wait, war {:?}",
        a[0].1
    );
}

#[tokio::test]
async fn in_progress_prevents_redelivery() {
    let server = server!();
    let e = env(&server).await;
    e.publisher
        .publish(&hash_job(), &EventContext::origin())
        .await
        .unwrap();
    let spec = spec_for(ConsumerSpec::work_queue(
        "hash-worker",
        HashRequestedV1::SUBJECT,
    ));
    let consumer = get_or_create_consumer(&e.js, &spec).await.unwrap();
    let calls: Arc<Mutex<Vec<u64>>> = Arc::default();
    let finished = Arc::new(Mutex::new(false));
    let (log, fin) = (calls.clone(), finished.clone());
    let token = CancellationToken::new();
    let t = token.clone();
    let task = tokio::spawn(async move {
        // Ohne Duplikat-Store und mit 2 Slots: eine Neuzustellung würde sofort sichtbar.
        run_consumer_with::<HashRequestedV1, _, _, _>(
            consumer,
            &NoStore,
            move |_, d| {
                let (log, fin) = (log.clone(), fin.clone());
                async move {
                    log.lock().unwrap().push(d.attempt());
                    tokio::time::sleep(Duration::from_millis(3200)).await; // > 3 × ack_wait
                    *fin.lock().unwrap() = true;
                    Ok(())
                }
            },
            t,
            2,
        )
        .await
        .unwrap();
    });
    eventually("Job fertig", Duration::from_secs(15), || {
        *finished.lock().unwrap()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    token.cancel();
    task.await.unwrap();
    assert_eq!(*calls.lock().unwrap(), vec![1]);
}

#[tokio::test]
async fn permissions_allow_analyzer_conventions() {
    let conf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/nats/nats.conf");
    let env_vars = [
        ("VP_NATS_SYS_PASSWORD", "dev-sys"),
        ("VP_NATS_ADMIN_PASSWORD", "dev-admin"),
        ("VP_NATS_ANALYZER_PASSWORD", "dev-analyzer"),
        ("VP_NATS_HASH_WORKER_PASSWORD", "dev-hash-worker"),
        ("VP_NATS_MATCHER_PASSWORD", "dev-matcher"),
        ("VP_NATS_ENCODER_PASSWORD", "dev-encoder"),
        ("VP_NATS_SORTER_PASSWORD", "dev-sorter"),
        ("VP_NATS_CATALOG_PASSWORD", "dev-catalog"),
    ];
    let Some(server) = NatsServer::start_with(Some(&conf), &env_vars) else {
        return;
    };
    let cfg =
        NatsConfig::new(server.url(), "analyzer").with_credentials("analyzer", "dev-analyzer");
    let client = connect(&cfg).await.unwrap();
    let js = jetstream::new(client.clone());

    ensure_streams(&js, StreamSetup::CreateOnly).await.unwrap();
    let spec = ConsumerSpec::durable("analyzer", "vp.match.completed");
    get_or_create_consumer(&js, &spec).await.unwrap();
    let publisher = Publisher::new(client, Source::new("analyzer", "nas-01").unwrap());
    publisher
        .publish(&probed(), &EventContext::origin())
        .await
        .unwrap();
}

#[tokio::test]
async fn invalid_consumer_spec_rejected_before_server() {
    let server = server!();
    let e = env(&server).await;
    let mut spec = ConsumerSpec::durable("analyzer", "vp.match.completed");
    spec.max_deliver = 4; // default backoff has 5 entries
    let name = spec.name.clone();
    let err = get_or_create_consumer(&e.js, &spec).await.err().unwrap();
    assert!(matches!(err, NatsError::Config(_)), "{err:?}");
    let stream = e.js.get_stream(&spec.stream).await.unwrap();
    assert!(
        stream
            .get_consumer::<jetstream::consumer::pull::Config>(&name)
            .await
            .is_err()
    );
}

/// Same form as the encoder's `work_queue_spec` (#257): empty backoff keeps `ack_wait` and the
/// server accepts any `max_deliver`.
#[tokio::test]
async fn encoder_style_work_queue_consumer_is_created() {
    let server = server!();
    let e = env(&server).await;
    for max_retries in [0_i64, 2] {
        let mut spec = ConsumerSpec::work_queue("encoder", "vp.encode.requested.hevc-x265");
        spec.ack_wait = Duration::from_secs(60);
        spec.max_deliver = max_retries + 2;
        spec.backoff = Vec::new();
        let c = get_or_create_consumer(&e.js, &spec).await.unwrap();
        let cfg = &c.cached_info().config;
        assert_eq!(cfg.ack_wait, Duration::from_secs(60));
        assert!(cfg.backoff.is_empty());
        assert_eq!(cfg.max_deliver, max_retries + 2);
    }
}
