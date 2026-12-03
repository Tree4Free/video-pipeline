//! Log forwarding end to end against a real `nats-server` (#366).
//!
//! `telemetry::init` installs a process-wide subscriber and buffer, so everything runs in one
//! test, one scenario after the other.

#[path = "support/nats_server.rs"]
mod nats_server;

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt;
use nats_server::NatsServer;
use serde_json::{Value, json};
use tracing::level_filters::LevelFilter;
use vp_common::generated::ServiceName;
use vp_common::nats::{NatsConfig, Source, StreamSetup};
use vp_common::runtime::{Runtime, RuntimeArgs, ServiceInfo};
use vp_common::telemetry;

const BASE: &str = "https://schemas.video-pipeline.invalid/";
const VIDEO_ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

fn schemas() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
}

fn read_json(rel: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(schemas().join(rel)).unwrap()).unwrap()
}

/// Validators for the envelope and the `log.batch` payload.
fn validators() -> (jsonschema::Validator, jsonschema::Validator) {
    let mut registry = jsonschema::Registry::new();
    for rel in [
        "envelope.schema.json",
        "defs/ulid.schema.json",
        "defs/video-id.schema.json",
        "defs/service-name.schema.json",
    ] {
        registry = registry
            .add(format!("{BASE}{rel}"), read_json(rel))
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    let mut batch = read_json("events/log.batch.v1.schema.json");
    batch["$id"] = format!("{BASE}events/log.batch.v1.schema.json").into();
    let envelope = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": format!("{BASE}envelope.schema.json") }))
        .unwrap();
    let payload = jsonschema::options()
        .with_registry(&registry)
        .build(&batch)
        .unwrap();
    (envelope, payload)
}

fn assert_valid(v: &jsonschema::Validator, value: &Value) {
    let errors: Vec<String> = v.iter_errors(value).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:#?}\n{value:#}");
}

fn args(status_pipe: Option<PathBuf>) -> RuntimeArgs {
    RuntimeArgs {
        storage_root: None,
        heartbeat_interval_s: 1,
        exit_with_parent: false,
        status_pipe,
    }
}

fn info(service: ServiceName) -> ServiceInfo {
    ServiceInfo {
        service,
        version: "0.0.0-test",
        commit: "unknown",
        stream_setup: StreamSetup::CreateOnly,
    }
}

/// Reads batches until one contains a record with `marker` as message; returns the subject, the
/// envelope and that record.
async fn wait_for_record(sub: &mut async_nats::Subscriber, marker: &str) -> (String, Value, Value) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let msg = sub.next().await.expect("subscription ended");
            let envelope: Value = serde_json::from_slice(&msg.payload).unwrap();
            let found = envelope["data"]["records"]
                .as_array()
                .and_then(|r| r.iter().find(|r| r["message"] == marker).cloned());
            if let Some(record) = found {
                return (msg.subject.to_string(), envelope, record);
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no log.batch with {marker:?} within 15 s"))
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

/// With the production permissions (`deploy/nats/nats.conf`): the analyzer may publish its own
/// batches and the catalog may read all of them.
async fn forwards_under_production_permissions() {
    let conf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/nats/nats.conf");
    let Some(server) = NatsServer::start_with(Some(&conf), &PROD_ENV) else {
        return;
    };
    let catalog =
        async_nats::ConnectOptions::with_user_and_password("catalog".into(), "dev-catalog".into())
            .connect(server.url())
            .await
            .unwrap();
    let mut sub = catalog.subscribe("vp.log.batch.>").await.unwrap();
    catalog.flush().await.unwrap();
    let rt = Runtime::start_with(
        info(ServiceName::Analyzer),
        args(None),
        NatsConfig::new(server.url(), "analyzer").with_credentials("analyzer", "dev-analyzer"),
        Source::new("analyzer", "prod").unwrap(),
    )
    .await
    .unwrap();
    tracing::info!("marker-prod");
    let (subject, _, _) = wait_for_record(&mut sub, "marker-prod").await;
    assert_eq!(subject, "vp.log.batch.analyzer");
    rt.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), rt.run_until_shutdown())
        .await
        .expect("run_until_shutdown returns")
        .unwrap();
}

#[cfg(unix)]
fn open_fifo(dir: &Path) -> (PathBuf, std::fs::File) {
    use std::os::unix::fs::OpenOptionsExt;
    let fifo = dir.join("status");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(&fifo)
        .unwrap();
    (fifo, reader)
}

#[cfg(unix)]
fn drain_lines(reader: &mut std::fs::File, buf: &mut Vec<u8>) -> Vec<Value> {
    use std::io::Read;
    let mut lines = Vec::new();
    loop {
        let mut chunk = [0u8; 4096];
        match reader.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        lines.push(serde_json::from_slice(&line).unwrap());
    }
    lines
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn log_batches_reach_nats_and_not_the_status_pipe() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    telemetry::init_with_forward_level("encoder", LevelFilter::INFO).unwrap();
    let (envelope_v, payload_v) = validators();

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.log.batch.>").await.unwrap();
    client.flush().await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (fifo, mut reader) = open_fifo(dir.path());
    let rt = Runtime::start_with(
        info(ServiceName::Encoder),
        args(Some(fifo)),
        NatsConfig::new(server.url(), "test"),
        Source::new("encoder", "logtest").unwrap(),
    )
    .await
    .unwrap();

    tracing::info!(video_id = VIDEO_ID, password = "hunter2", "marker-1");
    tracing::debug!("below the forward level");
    let (subject, envelope, record) = wait_for_record(&mut sub, "marker-1").await;
    assert_eq!(subject, "vp.log.batch.encoder");
    assert_valid(&envelope_v, &envelope);
    assert_eq!(envelope["type"], "log.batch");
    assert_eq!(envelope["source"], "encoder@logtest");
    assert_valid(&payload_v, &envelope["data"]);
    assert_eq!(envelope["data"]["service"], "encoder");
    assert_eq!(envelope["data"]["instance"], "encoder@logtest");
    assert_eq!(record["level"], "INFO");
    assert_eq!(record["video_id"], VIDEO_ID);
    assert_eq!(record["fields"]["password"], "[redacted]");
    assert_eq!(record["fields"]["video_id"], VIDEO_ID);

    // The status pipe saw heartbeats (so the runtime published through the mirror), but no batch.
    let mut buf = Vec::new();
    let mut lines = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !lines
        .iter()
        .any(|l: &Value| l["subject"] == "vp.service.heartbeat")
    {
        assert!(std::time::Instant::now() < deadline, "no heartbeat line");
        lines.extend(drain_lines(&mut reader, &mut buf));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tracing::info!("marker-2");
    wait_for_record(&mut sub, "marker-2").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    lines.extend(drain_lines(&mut reader, &mut buf));
    assert!(
        lines
            .iter()
            .all(|l| !l["subject"].as_str().unwrap().starts_with("vp.log.batch")),
        "{lines:?}"
    );

    // Logs written during shutdown still go out (final flush).
    tracing::warn!("marker-shutdown");
    rt.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), rt.run_until_shutdown())
        .await
        .expect("run_until_shutdown returns")
        .unwrap();
    wait_for_record(&mut sub, "marker-shutdown").await;

    forwards_under_production_permissions().await;
}
