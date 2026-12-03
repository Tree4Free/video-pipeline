mod support;

use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use support::*;
use vp_catalog::db::logs::{self, LogLevel, NewLog};
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

fn rec(n: u32, service: &str, level: LogLevel, msg: &str) -> NewLog {
    NewLog {
        ts: format!("2026-01-01T00:00:{n:02}.000Z"),
        service: service.into(),
        instance: format!("{service}@nas"),
        level,
        target: "vp_x::y".into(),
        message: msg.into(),
        fields: Map::new(),
        video_ulid: None,
    }
}

async fn store(app: &TestApp, rows: Vec<NewLog>) {
    app.writer
        .call(move |c| logs::insert_batch(c, "2026-01-02T00:00:00.000Z", &rows).map(|_| ()))
        .await
        .unwrap();
}

async fn seeded() -> (TestApp, String) {
    let app = test_app();
    app.writer
        .call(|conn| {
            videos::insert(
                conn,
                &NewVideo {
                    correlation_id: VID.into(),
                    original_name: "a.mkv".into(),
                    origin: "manual".into(),
                    origin_ref: None,
                    status: VideoStatus::Ingested,
                    sha256_original: "x".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )
        })
        .await
        .unwrap();
    let mut with_field = rec(3, "encoder", LogLevel::Debug, "frame");
    with_field.fields.insert("file".into(), json!("A_b.mkv"));
    with_field.fields.insert("n".into(), json!(5));
    with_field.fields.insert("ok".into(), json!(true));
    let mut video = rec(4, "sorter", LogLevel::Warn, "moved");
    video.video_ulid = Some(VID.into());
    store(
        &app,
        vec![
            rec(1, "analyzer", LogLevel::Info, "ingest a"),
            rec(2, "encoder", LogLevel::Error, "boom 100%"),
            with_field,
            video,
            rec(5, "catalog", LogLevel::Trace, "x100y"),
        ],
    )
    .await;
    let cookie = login(&app.router).await;
    (app, cookie)
}

/// Calls `/logs?<query>`, checks the contract and returns the body.
async fn search(app: &TestApp, cookie: &str, query: &str) -> Value {
    let r = get(&app.router, &format!("/api/v1/logs?{query}"), Some(cookie)).await;
    check(&OpenApi::load(), "searchLogs", &r, StatusCode::OK)
}

fn messages(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["message"].as_str().unwrap().to_owned())
        .collect()
}

async fn msgs(app: &TestApp, cookie: &str, query: &str) -> Vec<String> {
    messages(&search(app, cookie, query).await)
}

#[tokio::test]
async fn requires_a_session() {
    let app = test_app();
    let r = get(&app.router, "/api/v1/logs", None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn lists_newest_first_with_all_fields() {
    let (app, c) = seeded().await;
    let body = search(&app, &c, "").await;
    assert_eq!(
        messages(&body),
        ["x100y", "moved", "frame", "boom 100%", "ingest a"]
    );
    assert!(body["next_cursor"].is_null());
    assert!(body.get("total").is_none());
    let moved = &body["items"][1];
    assert_eq!(moved["service"], "sorter");
    assert_eq!(moved["instance"], "sorter@nas");
    assert_eq!(moved["level"], "WARN");
    assert_eq!(moved["target"], "vp_x::y");
    assert_eq!(moved["ts"], "2026-01-01T00:00:04.000Z");
    assert_eq!(moved["correlation_id"], VID);
    assert_eq!(moved["video_id"], 1);
    let frame = &body["items"][2];
    assert_eq!(
        frame["fields"],
        json!({"file": "A_b.mkv", "n": 5, "ok": true})
    );
    assert!(frame["correlation_id"].is_null());
    assert!(frame["video_id"].is_null());
}

#[tokio::test]
async fn filters() {
    let (app, c) = seeded().await;
    assert_eq!(
        msgs(&app, &c, "service=encoder&service=sorter").await,
        ["moved", "frame", "boom 100%"]
    );
    assert_eq!(msgs(&app, &c, "service=analyzer").await, ["ingest a"]);
    assert_eq!(
        msgs(&app, &c, "instance=encoder%40nas").await,
        ["frame", "boom 100%"]
    );
    assert!(msgs(&app, &c, "instance=encoder").await.is_empty());
    assert_eq!(msgs(&app, &c, "level=warn").await, ["moved", "boom 100%"]);
    assert_eq!(msgs(&app, &c, "level=ERROR").await, ["boom 100%"]);
    assert_eq!(msgs(&app, &c, "level=trace").await.len(), 5);
    // `from` inclusive, `to` exclusive; offsets are normalized to UTC.
    assert_eq!(
        msgs(
            &app,
            &c,
            "from=2026-01-01T00:00:02Z&to=2026-01-01T01:00:04%2B01:00"
        )
        .await,
        ["frame", "boom 100%"]
    );
    // LIKE wildcards are literal; the match is case-insensitive and includes fields.
    assert_eq!(msgs(&app, &c, "q=100%25").await, ["boom 100%"]);
    assert_eq!(msgs(&app, &c, "q=00_").await, Vec::<String>::new());
    assert_eq!(msgs(&app, &c, "q=BOOM").await, ["boom 100%"]);
    assert_eq!(msgs(&app, &c, "q=a_b").await, ["frame"]);
    assert_eq!(
        msgs(&app, &c, "service=encoder&level=error&q=boom").await,
        ["boom 100%"]
    );
}

#[tokio::test]
async fn video_filters() {
    let (app, c) = seeded().await;
    assert_eq!(msgs(&app, &c, "video_id=1").await, ["moved"]);
    assert_eq!(
        msgs(&app, &c, &format!("correlation_id={VID}")).await,
        ["moved"]
    );
    assert_eq!(
        msgs(&app, &c, &format!("video_id=1&correlation_id={VID}")).await,
        ["moved"]
    );
    // Unknown video, or contradicting ids: an empty page, not an error.
    assert!(msgs(&app, &c, "video_id=99").await.is_empty());
    assert!(
        msgs(
            &app,
            &c,
            "video_id=1&correlation_id=01JD7W3K5Q8Z9X2M4N6P8R0T2W"
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn pages_over_three_pages_without_gaps_or_duplicates() {
    let app = test_app();
    store(
        &app,
        (1..=6)
            .map(|i| rec(i, "analyzer", LogLevel::Info, &format!("m{i}")))
            .collect(),
    )
    .await;
    let c = login(&app.router).await;

    let p1 = search(&app, &c, "limit=2").await;
    assert_eq!(messages(&p1), ["m6", "m5"]);
    let cur1 = p1["next_cursor"].as_str().unwrap().to_owned();

    // New records arrive (and old ones are pruned) between the requests.
    store(
        &app,
        vec![
            rec(7, "analyzer", LogLevel::Info, "m7"),
            rec(8, "analyzer", LogLevel::Info, "m8"),
        ],
    )
    .await;
    app.writer
        .call(|c| logs::prune(c, "2026-01-01T00:00:02.000Z", 100, 100).map(|_| ()))
        .await
        .unwrap();

    let p2 = search(&app, &c, &format!("limit=2&cursor={cur1}")).await;
    assert_eq!(messages(&p2), ["m4", "m3"]);
    let cur2 = p2["next_cursor"].as_str().unwrap().to_owned();

    let p3 = search(&app, &c, &format!("limit=2&cursor={cur2}")).await;
    assert_eq!(messages(&p3), ["m2"]);
    assert!(p3["next_cursor"].is_null());
}

#[tokio::test]
async fn invalid_parameters_are_bad_requests() {
    let (app, c) = seeded().await;
    for q in [
        "level=fatal",
        "limit=0",
        "limit=501",
        "limit=x",
        "from=yesterday",
        "to=2026-01-01",
        "video_id=abc",
        "correlation_id=nope",
        "cursor=!!!",
        "cursor=a2%3Ax", // base64url of garbage
    ] {
        let r = get(&app.router, &format!("/api/v1/logs?{q}"), Some(&c)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}: {}", r.text());
        assert_problem(&r, StatusCode::BAD_REQUEST);
    }
}
