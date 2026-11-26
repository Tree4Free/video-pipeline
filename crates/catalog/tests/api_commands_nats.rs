//! Command-Endpunkt gegen einen echten `nats-server` (ohne installierten Server übersprungen).

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;
mod support;

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream;
use axum::http::{Method, StatusCode};
use futures::StreamExt;
use nats_server::NatsServer;
use serde_json::json;
use support::*;
use vp_catalog::api::commands::NatsCommandPublisher;
use vp_common::generated::Envelope;
use vp_common::nats::{
    NatsConfig, Publisher, Source, StreamSetup, connect, ensure_streams, wait_connected,
};

#[tokio::test]
async fn command_arrives_on_subject() {
    let Some(server) = NatsServer::start() else {
        eprintln!("nats-server not installed: skipped");
        return;
    };
    let client = connect(&NatsConfig::new(server.url(), "test"))
        .await
        .unwrap();
    wait_connected(&client, Duration::from_secs(10))
        .await
        .unwrap();
    ensure_streams(&jetstream::new(client.clone()), StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut sub = client.subscribe("vp.service.pause").await.unwrap();
    client.flush().await.unwrap();

    let publisher = Publisher::new(client, Source::new("catalog", "test").unwrap());
    let app = test_app_with_commands(Arc::new(NatsCommandPublisher::new(publisher)));
    let cookie = login(&app.router).await;
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/services/encoder@macmini/pause",
        Some(&cookie),
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());

    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("command received")
        .unwrap();
    let env: Envelope = serde_json::from_slice(&msg.payload).unwrap();
    assert_valid_command("vp.service.pause", &env);
    assert_eq!(r.json()["command_id"], env.id.as_str());
    assert_eq!(env.data["requested_by"], USER);
}
