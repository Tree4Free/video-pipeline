//! Abfrage-Responder gegen einen echten `nats-server` (Issue #12). Ohne Binary übersprungen.

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::time::Duration;

use nats_server::NatsServer;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};
use vp_catalog::db::{self, Readers};
use vp_catalog::queries;
use vp_common::nats::{NatsConfig, connect, wait_connected};

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

async fn client(server: &NatsServer) -> async_nats::Client {
    let c = connect(&NatsConfig::new(server.url(), "test"))
        .await
        .unwrap();
    wait_connected(&c, Duration::from_secs(10)).await.unwrap();
    c
}

fn start(c: &async_nats::Client, readers: &Readers, t: &CancellationToken) {
    tokio::spawn(queries::run(c.clone(), readers.clone().into(), t.clone()));
}

async fn request(
    c: &async_nats::Client,
    subject: &'static str,
    body: Value,
) -> async_nats::Message {
    // Der Responder abonniert asynchron: kurz wiederholen, bis jemand antwortet.
    for _ in 0..50 {
        match c.request(subject, body.to_string().into()).await {
            Ok(m) => return m,
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    panic!("no reply for {subject}");
}

async fn seed() -> (tempfile::TempDir, Readers) {
    let dir = tempfile::tempdir().unwrap();
    let (w, r) = db::open(dir.path().join("catalog.db"), 2).unwrap();
    w.call(|c| {
        videos::insert(
            c,
            &NewVideo {
                correlation_id: VID.into(),
                original_name: "a.mkv".into(),
                origin: "manual".into(),
                origin_ref: None,
                status: VideoStatus::Ingested,
                sha256_original: "a".repeat(64),
                created_at: "2026-01-01T00:00:00.000Z".into(),
            },
        )
        .map(|_| ())?;
        Ok(())
    })
    .await
    .unwrap();
    (dir, r)
}

#[tokio::test]
async fn request_reply_roundtrip() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    let c = client(&server).await;
    let (_d, readers) = seed().await;
    let token = CancellationToken::new();
    start(&c, &readers, &token);
    let m = request(&c, "vp.catalog.video.get", json!({ "video_id": VID })).await;
    assert!(m.headers.is_none());
    let v: Value = serde_json::from_slice(&m.payload).unwrap();
    assert_eq!(v["video_id"], VID);
    let m = request(&c, "vp.catalog.hashes.export", json!({})).await;
    let v: Value = serde_json::from_slice(&m.payload).unwrap();
    assert_eq!(v["next_cursor"], Value::Null);
    let m = request(&c, "vp.catalog.artists.list", json!({})).await;
    assert!(serde_json::from_slice::<Value>(&m.payload).unwrap()["artists"].is_array());
    token.cancel();
}

#[tokio::test]
async fn error_headers_over_nats() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    let c = client(&server).await;
    let (_d, readers) = seed().await;
    let token = CancellationToken::new();
    start(&c, &readers, &token);
    let m = request(
        &c,
        "vp.catalog.video.get",
        json!({ "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1W" }),
    )
    .await;
    let h = m.headers.expect("error headers");
    assert_eq!(h.get("Nats-Service-Error-Code").unwrap().as_str(), "404");
    assert!(h.get("Nats-Service-Error").is_some());
    assert!(m.payload.is_empty());
    let m = request(&c, "vp.catalog.video.get", json!({ "video_id": "x" })).await;
    assert_eq!(
        m.headers
            .unwrap()
            .get("Nats-Service-Error-Code")
            .unwrap()
            .as_str(),
        "400"
    );
    token.cancel();
}

#[tokio::test]
async fn queue_group_single_answer() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    let c = client(&server).await;
    let (_d, readers) = seed().await;
    let token = CancellationToken::new();
    start(&c, &readers, &token);
    start(&c, &readers, &token);
    let mut inbox = c.subscribe("probe.reply").await.unwrap();
    // Zweiten Responder anlaufen lassen, dann mit eigenem Reply-Subject anfragen.
    let _ = request(&c, "vp.catalog.artists.list", json!({})).await;
    c.publish_with_reply("vp.catalog.artists.list", "probe.reply", "{}".into())
        .await
        .unwrap();
    c.flush().await.unwrap();
    use futures::StreamExt;
    assert!(
        tokio::time::timeout(Duration::from_secs(5), inbox.next())
            .await
            .unwrap()
            .is_some()
    );
    let second = tokio::time::timeout(Duration::from_millis(500), inbox.next()).await;
    assert!(second.is_err(), "exactly one responder must answer");
    token.cancel();
}

#[tokio::test]
async fn query_client_video_get_ok_and_not_found() {
    use vp_common::generated::CatalogVideoGetRequestV1;
    use vp_common::nats::query::{NatsQueryClient, QueryClient};

    let Some(server) = NatsServer::start() else {
        return;
    };
    let c = client(&server).await;
    let (_d, readers) = seed().await;
    let token = CancellationToken::new();
    start(&c, &readers, &token);
    // Der Responder abonniert asynchron: warten, bis jemand antwortet.
    let _ = request(&c, "vp.catalog.video.get", json!({ "video_id": VID })).await;

    let qc = NatsQueryClient::new(c.clone(), Duration::from_secs(5));
    let req: CatalogVideoGetRequestV1 = serde_json::from_value(json!({ "video_id": VID })).unwrap();
    let v = qc.request(&req).await.unwrap();
    assert_eq!(v.video_id.to_string(), VID);

    let missing: CatalogVideoGetRequestV1 =
        serde_json::from_value(json!({ "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T9Z" })).unwrap();
    let e = qc.request(&missing).await.unwrap_err();
    assert!(e.is_not_found(), "{e}");
    token.cancel();
}
