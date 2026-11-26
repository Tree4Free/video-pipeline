//! Live-Subscriber gegen einen echten `nats-server` (ohne Binary übersprungen).

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nats_server::NatsServer;
use tokio_util::sync::CancellationToken;
use vp_catalog::db;
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};
use vp_catalog::live::progress::LiveProgress;
use vp_catalog::live::services::ServiceRegistry;
use vp_catalog::live::{subscriber, system_clock};
use vp_catalog::progress::ProgressSource;
use vp_common::generated::{EncodeProgressV1, ServiceHeartbeatV1};
use vp_common::nats::{EventContext, NatsConfig, Publisher, Source, connect, wait_connected};

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

fn data<T: serde::de::DeserializeOwned>(ty: &str) -> T {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/examples")
        .join(format!("{ty}.v1.json"));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    serde_json::from_value(v["data"].clone()).unwrap()
}

async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !cond() {
        assert!(Instant::now() < end, "timeout: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn heartbeat_and_progress_reach_registry() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    let client = connect(&NatsConfig::new(server.url(), "test"))
        .await
        .unwrap();
    wait_connected(&client, Duration::from_secs(10))
        .await
        .unwrap();
    let (writer, readers) = db::open_in_memory(1).unwrap();
    writer
        .call(|conn| {
            videos::insert(
                conn,
                &NewVideo {
                    correlation_id: VID.into(),
                    original_name: "a.mkv".into(),
                    origin: "manual".into(),
                    origin_ref: None,
                    status: VideoStatus::Encoding,
                    sha256_original: "x".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )
        })
        .await
        .unwrap();
    let services = Arc::new(ServiceRegistry::new(system_clock(), 3.0));
    let progress = Arc::new(LiveProgress::new(Arc::new(readers), system_clock()));
    let token = CancellationToken::new();
    let task = tokio::spawn(subscriber::run(
        client.clone(),
        services.clone(),
        progress.clone(),
        token.clone(),
    ));
    let publisher = Publisher::new(client.clone(), Source::new("encoder", "macmini").unwrap());
    // Abos sind erst nach dem Flush sicher aktiv.
    tokio::time::sleep(Duration::from_millis(300)).await;
    publisher
        .publish(
            &data::<ServiceHeartbeatV1>("service.heartbeat"),
            &EventContext::origin(),
        )
        .await
        .unwrap();
    publisher
        .publish(
            &data::<EncodeProgressV1>("encode.progress"),
            &EventContext::origin(),
        )
        .await
        .unwrap();
    eventually("heartbeat", || services.get("encoder@macmini").is_some()).await;
    eventually("progress", || progress.active().len() == 1).await;
    assert_eq!(progress.active()[0].instance, "encoder@macmini");
    token.cancel();
    task.await.unwrap().unwrap();
    drop(writer);
}
