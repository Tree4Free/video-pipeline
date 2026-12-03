//! WebSocket live stream (`docs/api/websocket.md`, Issue #116), without NATS: events are fed
//! through the internal `EventBus`, heartbeats and progress through their registries.

mod support;

use std::time::Duration;

use axum::http::{StatusCode, header};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use support::*;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use ulid::Ulid;
use vp_catalog::api::ws::WsConfig;
use vp_catalog::db::events;
use vp_catalog::db::logs::{LogLevel, StoredLog};
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};
use vp_catalog::live::events::{StoredEvent, VideoShort};
use vp_catalog::projection::record_from;
use vp_common::generated::{
    EncodeProgressV1, Envelope, Percent, ServiceHeartbeatV1, ServiceHeartbeatV1Status, ServiceName,
    VideoId,
};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const CORR: &str = "01JD7W0Q3Z5B8C2N4M6P9R1T3V";

struct Server {
    app: TestApp,
    addr: std::net::SocketAddr,
    cookie: String,
}

async fn serve(app: TestApp) -> Server {
    let cookie = login(&app.router).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server { app, addr, cookie }
}

impl Server {
    fn request(
        &self,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> tungstenite::http::Request<()> {
        let mut req = format!("ws://{}/api/v1/ws", self.addr)
            .into_client_request()
            .unwrap();
        if let Some(c) = cookie {
            req.headers_mut().insert(header::COOKIE, c.parse().unwrap());
        }
        if let Some(o) = origin {
            req.headers_mut().insert(header::ORIGIN, o.parse().unwrap());
        }
        req
    }

    async fn connect(&self) -> Ws {
        let (ws, resp) = tokio_tungstenite::connect_async(self.request(Some(&self.cookie), None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        ws
    }

    /// Connected and past `hello`.
    async fn connect_hello(&self) -> Ws {
        let mut ws = self.connect().await;
        assert_eq!(recv(&mut ws).await["type"], "hello");
        ws
    }
}

async fn recv_msg(ws: &mut Ws) -> Message {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("timed out waiting for a message")
            .expect("stream ended")
            .expect("websocket error");
        if !matches!(m, Message::Ping(_) | Message::Pong(_)) {
            return m;
        }
    }
}

async fn recv(ws: &mut Ws) -> Value {
    match recv_msg(ws).await {
        Message::Text(t) => serde_json::from_str(t.as_str()).unwrap(),
        other => panic!("expected text, got {other:?}"),
    }
}

/// Nothing arrives within `ms` (control frames are ignored).
async fn silent(ws: &mut Ws, ms: u64) {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        match tokio::time::timeout_at(end, ws.next()).await {
            Err(_) => return,
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            Ok(other) => panic!("unexpected message: {other:?}"),
        }
    }
}

async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}

async fn subscribe(ws: &mut Ws, id: &str, channels: Value, filter: Value, since: Option<&str>) {
    let mut m = json!({"type": "subscribe", "id": id, "channels": channels, "filter": filter});
    if let Some(s) = since {
        m["since"] = json!(s);
    }
    send(ws, m).await;
    let ack = recv(ws).await;
    assert_eq!(ack["type"], "subscribed", "{ack}");
    assert_eq!(ack["id"], id);
}

/// Lets the server drain its inputs, then returns every message received up to a `pong`.
async fn settle(ws: &mut Ws) -> Vec<Value> {
    tokio::time::sleep(Duration::from_millis(150)).await;
    send(ws, json!({"type": "ping", "nonce": "sync"})).await;
    let mut out = Vec::new();
    loop {
        let m = recv(ws).await;
        if m["type"] == "pong" {
            assert_eq!(m["nonce"], "sync");
            return out;
        }
        out.push(m);
    }
}

async fn sync(ws: &mut Ws) {
    let rest = settle(ws).await;
    assert!(rest.is_empty(), "unexpected messages: {rest:?}");
}

/// `(subscription, event id)` pairs of the `event` messages.
fn ids(msgs: &[Value]) -> Vec<(String, String)> {
    let mut v: Vec<_> = msgs
        .iter()
        .filter(|m| m["type"] == "event")
        .map(|m| {
            (
                m["subscription"].as_str().unwrap().to_owned(),
                m["event"]["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    v.sort();
    v
}

fn ulid(n: u64) -> String {
    Ulid::from_parts(1_800_000_000_000 + n, n as u128).to_string()
}

fn envelope(n: u64, ty: &str, source: &str, corr: &str) -> Envelope {
    serde_json::from_value(json!({
        "id": ulid(n), "type": ty, "version": 1, "source": source,
        "time": "2026-11-23T19:44:12.381Z", "subject": "video/x",
        "correlation_id": corr, "data": {}
    }))
    .unwrap()
}

fn stored(n: u64, ty: &str, source: &str, video: Option<i64>) -> StoredEvent {
    StoredEvent {
        envelope: envelope(n, ty, source, CORR),
        video: video.map(|id| VideoShort {
            id,
            status: "HASHED".into(),
            status_changed: true,
            encode_status: "NONE".into(),
            encode_status_changed: false,
        }),
    }
}

async fn store(app: &TestApp, evs: Vec<Envelope>) {
    app.writer
        .transaction(move |tx| {
            for e in &evs {
                events::insert(tx, &record_from(e).unwrap())?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

fn heartbeat(status: ServiceHeartbeatV1Status) -> ServiceHeartbeatV1 {
    ServiceHeartbeatV1 {
        capabilities: None,
        commit: None,
        host: "nas".try_into().unwrap(),
        instance: "encoder-nas".try_into().unwrap(),
        interval_s: Some(10.0),
        load: None,
        service: ServiceName::Encoder,
        started_at: None,
        status,
        status_detail: None,
        version: "0.1.0".try_into().unwrap(),
    }
}

// ───────────────────────────── connection ─────────────────────────────

#[tokio::test]
async fn hello_ping_and_invalid_messages() {
    let s = serve(test_app()).await;
    store(
        &s.app,
        vec![envelope(5, "video.hashed", "hash-worker@nas", CORR)],
    )
    .await;
    let mut ws = s.connect().await;
    let hello = recv(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["api_version"], "0.1.0");
    assert_eq!(hello["last_event_id"], ulid(5));
    assert!(hello["server_time"].as_str().unwrap().ends_with('Z'));

    send(&mut ws, json!({"type": "ping", "nonce": "42"})).await;
    assert_eq!(recv(&mut ws).await, json!({"type": "pong", "nonce": "42"}));

    ws.send(Message::Text("{nope".into())).await.unwrap();
    assert_eq!(recv(&mut ws).await["code"], "invalid_message");
    send(&mut ws, json!({"type": "dance"})).await;
    assert_eq!(recv(&mut ws).await["code"], "invalid_message");
    ws.send(Message::Binary(vec![1].into())).await.unwrap();
    assert_eq!(recv(&mut ws).await["code"], "invalid_message");

    send(
        &mut ws,
        json!({"type": "subscribe", "id": "s1", "channels": ["foo"]}),
    )
    .await;
    let e = recv(&mut ws).await;
    assert_eq!(
        (e["code"].as_str(), e["ref"].as_str()),
        (Some("invalid_filter"), Some("s1"))
    );
    // The connection stays usable.
    sync(&mut ws).await;
}

#[tokio::test]
async fn hello_without_events_has_null_last_event_id() {
    let s = serve(test_app()).await;
    let mut ws = s.connect().await;
    let hello = recv(&mut ws).await;
    assert!(hello["last_event_id"].is_null());
}

#[tokio::test]
async fn upgrade_without_session_is_401() {
    let s = serve(test_app()).await;
    let err = tokio_tungstenite::connect_async(s.request(None, None))
        .await
        .unwrap_err();
    let tungstenite::Error::Http(resp) = err else {
        panic!("expected an HTTP error, got {err:?}")
    };
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let err = tokio_tungstenite::connect_async(s.request(Some("vp_session=bogus"), None))
        .await
        .unwrap_err();
    assert!(matches!(err, tungstenite::Error::Http(r) if r.status() == StatusCode::UNAUTHORIZED));
}

#[tokio::test]
async fn upgrade_with_foreign_origin_is_403() {
    let s = serve(test_app()).await;
    for origin in ["https://evil.example", "null", "http://127.0.0.1:1"] {
        let err = tokio_tungstenite::connect_async(s.request(Some(&s.cookie), Some(origin)))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, tungstenite::Error::Http(r) if r.status() == StatusCode::FORBIDDEN),
            "{origin}: {err:?}"
        );
    }
    // Same origin works.
    let same = format!("http://{}", s.addr);
    let (_ws, resp) = tokio_tungstenite::connect_async(s.request(Some(&s.cookie), Some(&same)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
}

#[tokio::test]
async fn upgrade_responses_match_the_openapi_contract() {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    let app = test_app();
    let c = login(&app.router).await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/ws", None).await;
    check(&api, "openLiveStream", &r, StatusCode::UNAUTHORIZED);
    let r = get(&app.router, "/api/v1/ws", Some(&c)).await;
    check(&api, "openLiveStream", &r, StatusCode::UPGRADE_REQUIRED);
    let req = Request::builder()
        .uri("/api/v1/ws")
        .header(header::COOKIE, &c)
        .header(header::HOST, "catalog.local")
        .header(header::ORIGIN, "https://evil.example")
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let (parts, body) = resp.into_parts();
    let r = Resp {
        status: parts.status,
        headers: parts.headers,
        body: http_body_util::BodyExt::collect(body)
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    };
    check(&api, "openLiveStream", &r, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn plain_get_is_426() {
    let app = test_app();
    let c = login(&app.router).await;
    let r = get(&app.router, "/api/v1/ws", Some(&c)).await;
    assert_eq!(r.status, StatusCode::UPGRADE_REQUIRED, "{}", r.text());
    assert_eq!(r.header("upgrade"), Some("websocket"));
    let r = get(&app.router, "/api/v1/ws", None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn expired_session_sends_error_and_closes_4401() {
    let ws_cfg = WsConfig {
        session_check_interval: Duration::from_millis(50),
        ..Default::default()
    };
    let s = serve(test_app_with_ws(ws_cfg, 64)).await;
    let mut ws = s.connect_hello().await;
    sync(&mut ws).await;
    s.app.clock.advance(TTL + Duration::from_secs(60));
    let e = recv(&mut ws).await;
    assert_eq!(
        (e["type"].as_str(), e["code"].as_str()),
        (Some("error"), Some("session_expired"))
    );
    match recv_msg(&mut ws).await {
        Message::Close(Some(f)) => assert_eq!(f.code, CloseCode::Library(4401)),
        other => panic!("expected close 4401, got {other:?}"),
    }
}

#[tokio::test]
async fn silent_client_is_closed_after_the_pong_timeout() {
    let ws_cfg = WsConfig {
        ping_interval: Duration::from_millis(50),
        pong_timeout: Duration::from_millis(120),
        ..Default::default()
    };
    let s = serve(test_app_with_ws(ws_cfg, 64)).await;
    let mut ws = s.connect_hello().await;
    // Not reading means no automatic pongs.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut closed = false;
    while let Ok(Some(m)) = tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
        match m {
            Ok(Message::Close(Some(f))) => {
                assert_eq!(f.code, CloseCode::Away);
                closed = true;
                break;
            }
            Ok(_) => {}
            Err(_) => {
                closed = true;
                break;
            }
        }
    }
    assert!(closed, "connection was not closed");
}

// ───────────────────────────── events ─────────────────────────────

#[tokio::test]
async fn bus_event_reaches_the_subscriber_with_video() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    // Without a subscription nothing arrives.
    s.app
        .events
        .publish(stored(1, "video.hashed", "hash-worker@nas", Some(7)));
    silent(&mut ws, 150).await;

    subscribe(&mut ws, "all", json!(["events"]), json!({}), None).await;
    s.app
        .events
        .publish(stored(2, "video.hashed", "hash-worker@nas", Some(7)));
    let m = recv(&mut ws).await;
    assert_eq!(m["type"], "event");
    assert_eq!(m["subscription"], "all");
    assert_eq!(m["replay"], false);
    assert_eq!(m["event"]["id"], ulid(2));
    assert_eq!(m["event"]["type"], "video.hashed");
    assert_eq!(m["event"]["source"], "hash-worker@nas");
    assert_eq!(
        m["video"],
        json!({"id": 7, "status": "HASHED", "status_changed": true,
            "encode_status": "NONE", "encode_status_changed": false})
    );
    // An event without a video has no `video`.
    s.app
        .events
        .publish(stored(3, "artist.created", "catalog@nas", None));
    let m = recv(&mut ws).await;
    assert_eq!(m["event"]["id"], ulid(3));
    assert!(m.get("video").is_none());
}

#[tokio::test]
async fn filters_select_events() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    subscribe(
        &mut ws,
        "types",
        json!(["events"]),
        json!({"event_types": ["video.*", "encode.completed"]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "vid",
        json!(["events"]),
        json!({"video_ids": [7]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "svc",
        json!(["events"]),
        json!({"services": ["encoder"]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "corr",
        json!(["events"]),
        json!({"correlation_ids": ["01JD7W0Q3Z5B8C2N4M6P9R1T4Z"]}),
        None,
    )
    .await;

    s.app
        .events
        .publish(stored(1, "video.hashed", "hash-worker@nas", Some(7)));
    s.app
        .events
        .publish(stored(2, "encode.completed", "encoder@mac", Some(8)));
    s.app
        .events
        .publish(stored(3, "encode.failed", "encoder@mac", None));
    s.app
        .events
        .publish(stored(4, "artist.created", "catalog@nas", None));
    let got = ids(&settle(&mut ws).await);
    let want = |sub: &str, n: u64| (sub.to_owned(), ulid(n));
    let mut expected = vec![
        want("types", 1),
        want("types", 2),
        want("vid", 1),
        want("svc", 2),
        want("svc", 3),
    ];
    expected.sort();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn filter_fields_are_anded_and_correlation_matches() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    subscribe(
        &mut ws,
        "and",
        json!(["events"]),
        json!({"event_types": ["video.*"], "services": ["encoder"]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "corr",
        json!(["events"]),
        json!({"correlation_ids": [CORR]}),
        None,
    )
    .await;
    s.app
        .events
        .publish(stored(1, "video.hashed", "hash-worker@nas", None));
    s.app
        .events
        .publish(stored(2, "video.encoded", "encoder@mac", None));
    let got = ids(&settle(&mut ws).await);
    assert_eq!(
        got,
        vec![
            ("and".to_owned(), ulid(2)),
            ("corr".to_owned(), ulid(1)),
            ("corr".to_owned(), ulid(2)),
        ]
    );
}

#[tokio::test]
async fn unsubscribe_stops_delivery_and_same_id_replaces() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    subscribe(&mut ws, "a", json!(["events"]), json!({}), None).await;
    send(&mut ws, json!({"type": "unsubscribe", "id": "a"})).await;
    sync(&mut ws).await;
    s.app
        .events
        .publish(stored(1, "video.hashed", "analyzer@nas", None));
    sync(&mut ws).await;

    subscribe(
        &mut ws,
        "a",
        json!(["events"]),
        json!({"event_types": ["video.*"]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "a",
        json!(["events"]),
        json!({"event_types": ["encode.*"]}),
        None,
    )
    .await;
    s.app
        .events
        .publish(stored(2, "video.hashed", "analyzer@nas", None));
    s.app
        .events
        .publish(stored(3, "encode.completed", "analyzer@nas", None));
    assert_eq!(ids(&settle(&mut ws).await), vec![("a".to_owned(), ulid(3))]);
}

#[tokio::test]
async fn since_replays_matching_events_then_goes_live() {
    let s = serve(test_app()).await;
    store(
        &s.app,
        vec![
            envelope(1, "video.hashed", "hash-worker@nas", CORR),
            envelope(2, "video.probed", "analyzer@nas", CORR),
            envelope(3, "encode.completed", "encoder@mac", CORR),
            envelope(4, "video.encoded", "encoder@mac", CORR),
        ],
    )
    .await;
    let mut ws = s.connect_hello().await;
    subscribe(
        &mut ws,
        "r",
        json!(["events"]),
        json!({"event_types": ["video.*"]}),
        Some(&ulid(1)),
    )
    .await;
    for n in [2, 4] {
        let m = recv(&mut ws).await;
        assert_eq!(m["type"], "event");
        assert_eq!(m["replay"], true);
        assert_eq!(m["subscription"], "r");
        assert_eq!(m["event"]["id"], ulid(n));
    }
    s.app
        .events
        .publish(stored(5, "video.hashed", "analyzer@nas", None));
    let m = recv(&mut ws).await;
    assert_eq!(
        (m["replay"].clone(), m["event"]["id"].clone()),
        (json!(false), json!(ulid(5)))
    );
    sync(&mut ws).await;
}

#[tokio::test]
async fn replay_adds_video_projection() {
    let s = serve(test_app()).await;
    let id = s
        .app
        .writer
        .call(|c| {
            videos::insert(
                c,
                &NewVideo {
                    correlation_id: CORR.into(),
                    original_name: "x.mkv".into(),
                    origin: "manual".into(),
                    origin_ref: None,
                    status: VideoStatus::Hashed,
                    sha256_original: "s".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )
        })
        .await
        .unwrap();
    let mut e = envelope(2, "video.hashed", "hash-worker@nas", CORR);
    e.data.insert("video_id".into(), json!(CORR));
    store(&s.app, vec![e]).await;
    let mut ws = s.connect_hello().await;
    subscribe(
        &mut ws,
        "r",
        json!(["events"]),
        json!({"video_ids": [id]}),
        Some(&ulid(1)),
    )
    .await;
    let m = recv(&mut ws).await;
    assert_eq!(
        m["video"],
        json!({"id": id, "status": "HASHED", "status_changed": false,
            "encode_status": "NONE", "encode_status_changed": false})
    );
}

#[tokio::test]
async fn replay_is_truncated_after_the_limit() {
    let s = serve(test_app()).await;
    let evs: Vec<_> = (1..=1001)
        .map(|n| envelope(n, "video.hashed", "analyzer@nas", CORR))
        .collect();
    store(&s.app, evs).await;
    let mut ws = s.connect_hello().await;
    subscribe(
        &mut ws,
        "r",
        json!(["events"]),
        json!({}),
        Some("00000000000000000000000000"),
    )
    .await;
    for n in 1..=1000 {
        let m = recv(&mut ws).await;
        assert_eq!(
            (m["type"].as_str(), m["replay"].as_bool()),
            (Some("event"), Some(true))
        );
        assert_eq!(m["event"]["id"], ulid(n));
    }
    let e = recv(&mut ws).await;
    assert_eq!(
        (e["type"].as_str(), e["code"].as_str(), e["ref"].as_str()),
        (Some("error"), Some("replay_truncated"), Some("r"))
    );
    // Exactly the limit is not truncated.
    subscribe(&mut ws, "r2", json!(["events"]), json!({}), Some(&ulid(1))).await;
    for _ in 0..1000 {
        assert_eq!(recv(&mut ws).await["type"], "event");
    }
    sync(&mut ws).await;
}

// ───────────────────────────── heartbeats ─────────────────────────────

#[tokio::test]
async fn heartbeat_channel_forwards_heartbeats_and_one_offline() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    subscribe(&mut ws, "svc", json!(["heartbeats"]), json!({}), None).await;
    subscribe(
        &mut ws,
        "other",
        json!(["heartbeats"]),
        json!({"services": ["analyzer"]}),
        None,
    )
    .await;
    s.app.services.record(
        "encoder@nas",
        heartbeat(ServiceHeartbeatV1Status::Running),
        std::time::SystemTime::now(),
    );
    let m = recv(&mut ws).await;
    assert_eq!(
        (m["type"].as_str(), m["subscription"].as_str()),
        (Some("heartbeat"), Some("svc"))
    );
    assert_eq!(m["instance"]["instance"], "encoder@nas");
    assert_eq!(m["instance"]["status"], "online");
    sync(&mut ws).await;

    s.app.clock.advance(Duration::from_secs(3600));
    s.app.services.sweep();
    s.app.services.sweep();
    let msgs = settle(&mut ws).await;
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert_eq!(msgs[0]["type"], "heartbeat");
    assert_eq!(msgs[0]["instance"]["status"], "offline");
    assert_eq!(msgs[0]["subscription"], "svc");
}

// ───────────────────────────── progress ─────────────────────────────

async fn insert_encoding_video(app: &TestApp, ulid: Ulid) -> i64 {
    let corr = ulid.to_string();
    app.writer
        .call(move |c| {
            videos::insert(
                c,
                &NewVideo {
                    correlation_id: corr,
                    original_name: "x.mkv".into(),
                    origin: "manual".into(),
                    origin_ref: None,
                    status: VideoStatus::Encoding,
                    sha256_original: "s".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )
        })
        .await
        .unwrap()
}

async fn report(app: &TestApp, video: Ulid, percent: f64) {
    app.progress
        .record(
            &EncodeProgressV1 {
                attempt: std::num::NonZeroU64::new(1),
                encoded_s: None,
                eta_s: Some(30.0),
                fps: Some(25.0),
                percent: Percent(percent),
                profile: "av1-archive".try_into().unwrap(),
                speed: Some(1.5),
                video_id: VideoId(video.to_string().parse().unwrap()),
            },
            "encoder@nas",
            std::time::SystemTime::now(),
        )
        .await;
}

#[tokio::test]
async fn progress_is_throttled_per_video_and_the_last_value_arrives() {
    let ws_cfg = WsConfig {
        progress_interval: Duration::from_millis(400),
        ..Default::default()
    };
    let s = serve(test_app_with_ws(ws_cfg, 64)).await;
    let (v1, v2) = (
        Ulid::from_parts(1_700_000_000_000, 1),
        Ulid::from_parts(1_700_000_000_000, 2),
    );
    let id1 = insert_encoding_video(&s.app, v1).await;
    insert_encoding_video(&s.app, v2).await;
    let mut ws = s.connect_hello().await;
    subscribe(
        &mut ws,
        "p",
        json!(["progress"]),
        json!({"video_ids": [id1]}),
        None,
    )
    .await;
    subscribe(&mut ws, "all", json!(["progress"]), json!({}), None).await;
    for i in 1..=10 {
        report(&s.app, v1, f64::from(i) * 10.0).await;
    }
    report(&s.app, v2, 5.0).await;
    let start = tokio::time::Instant::now();
    // Per subscription: the first value at once, the newest one after the interval.
    let mut got: Vec<(String, f64, u128)> = Vec::new();
    let mut other = 0;
    while got.len() + other < 5 {
        let m = recv(&mut ws).await;
        assert_eq!(m["type"], "progress");
        assert_eq!(m["event_type"], "encode.progress");
        if m["progress"]["video_id"] == json!(id1) {
            got.push((
                m["subscription"].as_str().unwrap().to_owned(),
                m["progress"]["percent"].as_f64().unwrap(),
                start.elapsed().as_millis(),
            ));
        } else {
            other += 1;
        }
    }
    silent(&mut ws, 600).await;
    for sub in ["p", "all"] {
        let mine: Vec<_> = got.iter().filter(|g| g.0 == sub).collect();
        assert_eq!(mine.len(), 2, "{sub}: {got:?}");
        assert_eq!(mine[0].1, 10.0, "first value goes out at once");
        assert_eq!(mine[1].1, 100.0, "the newest value is sent last");
        assert!(
            mine[1].2 >= 200,
            "second value must wait for the interval: {got:?}"
        );
    }
    assert_eq!(other, 1, "the other video is throttled separately");
}

#[tokio::test]
async fn progress_matches_correlation_filter() {
    let s = serve(test_app()).await;
    let (v1, v2) = (
        Ulid::from_parts(1_700_000_000_000, 1),
        Ulid::from_parts(1_700_000_000_000, 2),
    );
    insert_encoding_video(&s.app, v1).await;
    insert_encoding_video(&s.app, v2).await;
    let mut ws = s.connect_hello().await;
    subscribe(
        &mut ws,
        "p",
        json!(["progress"]),
        json!({"correlation_ids": [v2.to_string()]}),
        None,
    )
    .await;
    report(&s.app, v1, 10.0).await;
    report(&s.app, v2, 20.0).await;
    let msgs = settle(&mut ws).await;
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert_eq!(msgs[0]["progress"]["percent"], 20.0);
}

// ───────────────────────────── slow client ─────────────────────────────

#[tokio::test]
async fn slow_client_gets_slow_consumer_and_4408() {
    let ws_cfg = WsConfig {
        send_timeout: Duration::from_millis(200),
        ..Default::default()
    };
    let s = serve(test_app_with_ws(ws_cfg, 4)).await;
    let mut ws = s.connect_hello().await;
    subscribe(&mut ws, "all", json!(["events"]), json!({}), None).await;
    // The client stops reading; large events fill the socket buffers until sending stalls.
    let big = "x".repeat(256 * 1024);
    for n in 1..=200u64 {
        let mut ev = stored(n, "video.hashed", "analyzer@nas", None);
        ev.envelope.data.insert("blob".into(), json!(big));
        s.app.events.publish(ev);
        tokio::task::yield_now().await;
        if n % 10 == 0 {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
    // Reading now: the stream ends with the close code (messages before it are fine).
    let mut code = None;
    let mut error = false;
    while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(10), ws.next()).await {
        match m {
            Message::Text(t) => {
                error |= serde_json::from_str::<Value>(t.as_str())
                    .is_ok_and(|v| v["code"] == "slow_consumer");
            }
            Message::Close(Some(f)) => {
                code = Some(f.code);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(
        code,
        Some(CloseCode::Library(4408)),
        "error message seen: {error}"
    );
}

// ───────────────────────────── logs ─────────────────────────────

const LOG_VIDEO: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

fn log_rec(id: i64, service: &str, level: LogLevel, message: &str) -> StoredLog {
    let mut fields = serde_json::Map::new();
    fields.insert("path".into(), json!("/data/Inbox/Clip.mp4"));
    StoredLog {
        id,
        ts: format!("2026-11-23T19:44:{id:02}.000Z"),
        service: service.into(),
        instance: format!("{service}@macmini"),
        level,
        target: "vp_x::y".into(),
        message: message.into(),
        fields,
        video_ulid: None,
        video_id: None,
    }
}

/// `(subscription, log id)` pairs of the `log` messages.
fn log_ids(msgs: &[Value]) -> Vec<(String, i64)> {
    let mut v: Vec<_> = msgs
        .iter()
        .filter(|m| m["type"] == "log")
        .map(|m| {
            (
                m["subscription"].as_str().unwrap().to_owned(),
                m["log"]["id"].as_i64().unwrap(),
            )
        })
        .collect();
    v.sort();
    v
}

fn pairs(p: &[(&str, i64)]) -> Vec<(String, i64)> {
    p.iter().map(|(s, i)| ((*s).to_owned(), *i)).collect()
}

#[tokio::test]
async fn logs_channel_delivers_matching_records() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    subscribe(&mut ws, "all", json!(["logs"]), json!({}), None).await;
    subscribe(
        &mut ws,
        "enc",
        json!(["logs"]),
        json!({"services": ["encoder"]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "inst",
        json!(["logs"]),
        json!({"instance": "analyzer@macmini"}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "warn",
        json!(["logs"]),
        json!({"level": "WARN"}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "q",
        json!(["logs"]),
        json!({"q": "CLIP.mp4"}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "vid",
        json!(["logs"]),
        json!({"video_ids": [7, 8]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "corr",
        json!(["logs"]),
        json!({"correlation_ids": [LOG_VIDEO]}),
        None,
    )
    .await;
    subscribe(
        &mut ws,
        "and",
        json!(["logs"]),
        json!({"services": ["encoder"], "level": "info", "q": "slow"}),
        None,
    )
    .await;

    let mut with_video = log_rec(4, "encoder", LogLevel::Info, "slow start");
    with_video.video_id = Some(7);
    with_video.video_ulid = Some(LOG_VIDEO.into());
    let mut other_video = log_rec(5, "analyzer", LogLevel::Debug, "probe done");
    other_video.video_id = Some(9);
    for l in [
        log_rec(1, "encoder", LogLevel::Error, "boom"),
        log_rec(2, "analyzer", LogLevel::Warn, "slow probe"),
        log_rec(3, "catalog", LogLevel::Info, "hello"),
        with_video,
        other_video,
    ] {
        s.app.logs.publish(l);
    }
    let msgs = settle(&mut ws).await;
    assert_eq!(
        log_ids(&msgs),
        pairs(&[
            ("all", 1),
            ("all", 2),
            ("all", 3),
            ("all", 4),
            ("all", 5),
            ("and", 4),
            ("corr", 4),
            ("enc", 1),
            ("enc", 4),
            ("inst", 2),
            ("inst", 5),
            ("q", 1),
            ("q", 2),
            ("q", 3),
            ("q", 4),
            ("q", 5),
            ("vid", 4),
            ("warn", 1),
            ("warn", 2),
        ])
    );
    // The message has the shape of `LogEntry` (as in `GET /logs`).
    let m = msgs
        .iter()
        .find(|m| m["type"] == "log" && m["log"]["id"] == 4)
        .unwrap();
    assert_eq!(m["log"]["correlation_id"], LOG_VIDEO);
    assert_eq!(m["log"]["video_id"], 7);
    OpenApi::load().validate_response(
        "searchLogs",
        200,
        &json!({"items": [m["log"].clone()], "next_cursor": null}),
    );
}

#[tokio::test]
async fn logs_channel_not_delivered_without_subscription() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    subscribe(&mut ws, "ev", json!(["events"]), json!({}), None).await;
    s.app
        .logs
        .publish(log_rec(1, "encoder", LogLevel::Error, "boom"));
    sync(&mut ws).await;

    subscribe(&mut ws, "lg", json!(["logs"]), json!({}), None).await;
    s.app
        .logs
        .publish(log_rec(2, "encoder", LogLevel::Error, "boom"));
    assert_eq!(log_ids(&settle(&mut ws).await), pairs(&[("lg", 2)]));

    send(&mut ws, json!({"type": "unsubscribe", "id": "lg"})).await;
    sync(&mut ws).await;
    s.app
        .logs
        .publish(log_rec(3, "encoder", LogLevel::Error, "boom"));
    sync(&mut ws).await;

    // A later logs subscription gets only records published after it.
    subscribe(&mut ws, "lg2", json!(["logs"]), json!({}), None).await;
    s.app
        .logs
        .publish(log_rec(4, "encoder", LogLevel::Error, "boom"));
    assert_eq!(log_ids(&settle(&mut ws).await), pairs(&[("lg2", 4)]));
}

#[tokio::test]
async fn logs_overflow_sends_logs_dropped_and_keeps_connection() {
    let s = serve(test_app_with_ws_logs(WsConfig::default(), 64, 4)).await;
    let mut ws = s.connect_hello().await;
    subscribe(&mut ws, "lg", json!(["logs"]), json!({}), None).await;
    subscribe(&mut ws, "other", json!(["events"]), json!({}), None).await;
    // No `await` in between (current-thread runtime): the session cannot keep up.
    for id in 1..=50 {
        s.app
            .logs
            .publish(log_rec(id, "encoder", LogLevel::Info, "x"));
    }
    let msgs = settle(&mut ws).await;
    let dropped: Vec<_> = msgs
        .iter()
        .filter(|m| m["type"] == "logs_dropped")
        .collect();
    assert_eq!(dropped.len(), 1, "{msgs:?}");
    assert_eq!(
        dropped[0],
        &json!({"type": "logs_dropped", "subscription": "lg", "count": 46})
    );
    assert_eq!(
        log_ids(&msgs),
        pairs(&[("lg", 47), ("lg", 48), ("lg", 49), ("lg", 50)])
    );
    assert_eq!(msgs.len(), 5);
    assert_eq!(msgs[0]["type"], "logs_dropped");
    // Still open, and new records are delivered.
    s.app
        .logs
        .publish(log_rec(51, "encoder", LogLevel::Info, "x"));
    assert_eq!(log_ids(&settle(&mut ws).await), pairs(&[("lg", 51)]));
}

#[tokio::test]
async fn invalid_logs_filter_is_rejected_with_ref() {
    let s = serve(test_app()).await;
    let mut ws = s.connect_hello().await;
    send(
        &mut ws,
        json!({"type": "subscribe", "id": "bad", "channels": ["logs"],
               "filter": {"level": "loud"}}),
    )
    .await;
    let e = recv(&mut ws).await;
    assert_eq!(
        (e["type"].as_str(), e["code"].as_str()),
        (Some("error"), Some("invalid_filter"))
    );
    assert_eq!(e["ref"], "bad");
    sync(&mut ws).await;
}
