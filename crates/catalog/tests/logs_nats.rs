//! Log ingest against a real `nats-server`: `log.batch` on `vp.log.batch.<service>` → table →
//! `GET /logs` and `LogBus` (issue #370). Skipped without `nats-server`.

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;
mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use nats_server::NatsServer;
use serde_json::{Value, json};
use support::*;
use tokio_util::sync::CancellationToken;
use vp_catalog::logs::{self, Sink};
use vp_common::generated::LogBatchV1;
use vp_common::nats::{EventContext, NatsConfig, Publisher, Source, connect, wait_connected};

#[tokio::test]
async fn published_batch_is_stored_served_and_broadcast() {
    let Some(server) = NatsServer::start() else {
        return;
    };
    let client = connect(&NatsConfig::new(server.url(), "test"))
        .await
        .unwrap();
    wait_connected(&client, Duration::from_secs(10))
        .await
        .unwrap();

    let app = test_app();
    let mut rx = app.logs.subscribe();
    let sink = Sink {
        writer: app.writer.clone(),
        readers: app.state.readers.clone(),
        bus: app.logs.clone(),
        inserted: Arc::default(),
    };
    let token = CancellationToken::new();
    let task = tokio::spawn(logs::run(client.clone(), sink, token.clone()));
    // Subscriptions are only certain to be active after a round trip.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let batch: LogBatchV1 = serde_json::from_value(json!({
        "service": "encoder",
        "instance": "encoder@macmini",
        "dropped": 0,
        "records": [{
            "ts": "2026-11-23T19:44:12.250Z",
            "level": "WARN",
            "target": "vp_encoder::job",
            "message": "slow frame",
            "fields": {"fps": 12.5}
        }]
    }))
    .unwrap();
    let publisher = Publisher::new(client.clone(), Source::new("encoder", "macmini").unwrap());
    publisher
        .publish_to::<LogBatchV1>("encoder", &batch, &EventContext::origin())
        .await
        .unwrap();

    let live = tokio::time::timeout(Duration::from_secs(15), rx.recv())
        .await
        .expect("bus message")
        .unwrap();
    assert_eq!(live.message, "slow frame");
    assert_eq!(live.service, "encoder");

    let cookie = login(&app.router).await;
    let end = Instant::now() + Duration::from_secs(15);
    let body: Value = loop {
        let r = get(&app.router, "/api/v1/logs?service=encoder", Some(&cookie)).await;
        let body = check(&OpenApi::load(), "searchLogs", &r, StatusCode::OK);
        if !body["items"].as_array().unwrap().is_empty() {
            break body;
        }
        assert!(Instant::now() < end, "log not stored");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let item = &body["items"][0];
    assert_eq!(item["message"], "slow frame");
    assert_eq!(item["level"], "WARN");
    assert_eq!(item["instance"], "encoder@macmini");
    assert_eq!(item["fields"]["fps"], 12.5);
    assert_eq!(item["id"], live.id);

    token.cancel();
    task.await.unwrap().unwrap();
}
