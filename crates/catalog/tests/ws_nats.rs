//! End to end with a real `nats-server`: event on NATS → JetStream consumer → projection →
//! WebSocket client (Issue #116). Skipped without `nats-server`.

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;
mod support;

use std::path::Path;
use std::time::Duration;

use async_nats::jetstream;
use futures::{SinkExt, StreamExt};
use nats_server::NatsServer;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;
use vp_catalog::projection::consumer;
use vp_common::generated::VideoIngestedV1;
use vp_common::nats::{
    EventContext, NatsConfig, Publisher, Source, StreamSetup, connect, ensure_streams,
    wait_connected,
};

async fn next_json<S>(ws: &mut S) -> Value
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        let m = tokio::time::timeout(Duration::from_secs(15), ws.next())
            .await
            .expect("timeout waiting for a WebSocket message")
            .expect("stream ended")
            .expect("websocket error");
        if let Message::Text(t) = m {
            return serde_json::from_str(t.as_str()).unwrap();
        }
    }
}

#[tokio::test]
async fn nats_event_reaches_the_websocket_client() {
    let Some(server) = NatsServer::start() else {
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
    let publisher = Publisher::new(client, Source::new("analyzer", "test").unwrap());

    let app = support::test_app();
    let cookie = support::login(&app.router).await;
    let token = CancellationToken::new();
    let consumer_task = tokio::spawn(consumer::run(
        js.clone(),
        app.writer.clone(),
        app.naming.clone(),
        app.events.clone(),
        app.progress.clone(),
        token.clone(),
        None,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut req = format!("ws://{addr}/api/v1/ws")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    ws.send(Message::Text(
        json!({"type": "subscribe", "id": "s", "channels": ["events"],
               "filter": {"event_types": ["video.*"]}})
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "subscribed");

    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas/examples/video.ingested.v1.json");
    let ex: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let ingested: VideoIngestedV1 = serde_json::from_value(ex["data"].clone()).unwrap();
    let ctx = EventContext::for_video(&ingested.video_id);
    publisher.publish(&ingested, &ctx).await.unwrap();

    let m = next_json(&mut ws).await;
    assert_eq!(m["type"], "event");
    assert_eq!(m["event"]["type"], "video.ingested");
    assert_eq!(m["replay"], false);
    assert_eq!(m["video"]["status"], "INGESTED");
    assert_eq!(m["video"]["status_changed"], true);

    token.cancel();
    consumer_task.await.unwrap().unwrap();
}
