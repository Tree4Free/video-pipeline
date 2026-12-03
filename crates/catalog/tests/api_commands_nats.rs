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

/// #363: the purge commands reach `VP_EVENTS` on `vp.trash.purge` with the trash ULID from
/// `trash.added` (single) or `all: true`, and validate against the command schema.
#[tokio::test]
async fn trash_purge_reaches_stream_with_ulid() {
    use vp_catalog::db::trash::{self, NewTrashEntry};
    const ULID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T9Z";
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
    let js = jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let publisher = Publisher::new(client, Source::new("catalog", "test").unwrap());
    let app = test_app_with_commands(Arc::new(NatsCommandPublisher::new(publisher)));
    let id = app
        .writer
        .call(|conn| {
            let id = trash::insert(
                conn,
                &NewTrashEntry {
                    video_id: None,
                    path: "trash/a".into(),
                    kind: "original".into(),
                    size_bytes: 10,
                    added_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )?;
            trash::set_ulid(conn, id, ULID)?;
            Ok(id)
        })
        .await
        .unwrap();
    let cookie = login(&app.router).await;
    let stream = js.get_stream("VP_EVENTS").await.unwrap();
    let last = || async {
        let msg = stream
            .get_last_raw_message_by_subject("vp.trash.purge")
            .await
            .expect("command stored in VP_EVENTS");
        let env: Envelope = serde_json::from_slice(&msg.payload).unwrap();
        assert_valid_command("vp.trash.purge", &env);
        env
    };

    let r = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/trash/{id}/purge"),
        Some(&cookie),
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let env = last().await;
    assert_eq!(env.data["trash_ids"], json!([ULID]));
    assert!(env.data.get("all").is_none());

    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/trash/purge",
        Some(&cookie),
        Some(json!({"confirm": true, "expected_count": 1})),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let env = last().await;
    assert_eq!(env.data["all"], true);
    assert!(env.data.get("trash_ids").is_none());
}
