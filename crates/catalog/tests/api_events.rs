mod support;

use axum::http::StatusCode;
use serde_json::Value;
use support::*;
use ulid::Ulid;
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};

fn ulid(n: u64) -> String {
    Ulid::from_parts(1_700_000_000_000 + n, 0).to_string()
}

struct Seed {
    corr: u64,
    ty: &'static str,
    source: &'static str,
    time: &'static str,
    data: &'static str,
}

const SEED: [Seed; 5] = [
    Seed {
        corr: 1,
        ty: "video.ingested",
        source: "analyzer@nas-01",
        time: "2026-01-01T00:00:01.000Z",
        data: r#"{"name":"Sommer.mp4"}"#,
    },
    Seed {
        corr: 1,
        ty: "video.probed",
        source: "analyzer@nas-01",
        time: "2026-01-01T00:00:02.000Z",
        data: r#"{"codec":"h264"}"#,
    },
    Seed {
        corr: 2,
        ty: "video.ingested",
        source: "analyzer@nas-02",
        time: "2026-01-01T00:00:03.000Z",
        data: r#"{"name":"Winter.mp4"}"#,
    },
    Seed {
        corr: 1,
        ty: "encode.completed",
        source: "encoder@macmini",
        time: "2026-01-01T00:00:04.000Z",
        data: r#"{"ratio":0.4}"#,
    },
    Seed {
        corr: 2,
        ty: "encode.failed",
        source: "encoder@macmini",
        time: "2026-01-02T00:00:00.000Z",
        data: r#"{"reason":"100% broken"}"#,
    },
];

async fn seeded() -> (TestApp, String) {
    let app = test_app();
    let (c1, c2) = (ulid(1000), ulid(2000));
    let (w1, w2) = (c1.clone(), c2.clone());
    app.writer
        .call(move |conn| {
            for (corr, name) in [(&w1, "a"), (&w2, "b")] {
                videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr.clone(),
                        original_name: format!("{name}.mkv"),
                        origin: "manual".into(),
                        origin_ref: None,
                        status: VideoStatus::Ingested,
                        sha256_original: format!("sha-{name}"),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                    },
                )?;
            }
            for (i, s) in SEED.iter().enumerate() {
                events::insert(
                    conn,
                    &EventRecord {
                        id: ulid(i as u64 + 1),
                        r#type: s.ty.into(),
                        version: 1,
                        source: s.source.into(),
                        time: s.time.into(),
                        subject: (s.corr == 1).then(|| "video/1".to_owned()),
                        correlation_id: Some(if s.corr == 1 { w1.clone() } else { w2.clone() }),
                        causation_id: None,
                        data: s.data.into(),
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let cookie = login(&app.router).await;
    (app, cookie)
}

/// Ruft `/events?<query>` auf, prüft den Contract und liefert die ULID-Endziffern der Treffer.
async fn search(app: &TestApp, cookie: &str, query: &str) -> (Value, Vec<String>) {
    let api = OpenApi::load();
    let r = get(
        &app.router,
        &format!("/api/v1/events?{query}"),
        Some(cookie),
    )
    .await;
    let body = check(&api, "searchEvents", &r, StatusCode::OK);
    let ids = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let n = e["id"]
                .as_str()
                .unwrap()
                .parse::<Ulid>()
                .unwrap()
                .timestamp_ms()
                - 1_700_000_000_000;
            n.to_string()
        })
        .collect();
    (body, ids)
}

async fn ids(app: &TestApp, cookie: &str, query: &str) -> Vec<String> {
    search(app, cookie, query).await.1
}

#[tokio::test]
async fn list_events_pages_with_cursor() {
    let (app, c) = seeded().await;
    let (p1, ids1) = search(&app, &c, "limit=2").await;
    assert_eq!(ids1, ["5", "4"]);
    assert_eq!(p1["total"], 5);
    let cursor = p1["next_cursor"].as_str().unwrap().to_owned();
    let (p2, ids2) = search(&app, &c, &format!("limit=2&cursor={cursor}")).await;
    assert_eq!(ids2, ["3", "2"]);
    let cursor = p2["next_cursor"].as_str().unwrap().to_owned();
    let (p3, ids3) = search(&app, &c, &format!("limit=2&cursor={cursor}")).await;
    assert_eq!(ids3, ["1"]);
    assert!(p3["next_cursor"].is_null());
    assert!(p3.as_object().unwrap().contains_key("next_cursor"));
    // Alles auf einer Seite.
    let (all, _) = search(&app, &c, "").await;
    assert!(all["next_cursor"].is_null());
}

#[tokio::test]
async fn invalid_params_are_400() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    for q in [
        "limit=0",
        "limit=501",
        "limit=abc",
        "cursor=%21%21",
        "order=sideways",
        "from=yesterday",
        "to=2026-01-01",
        "video_id=x",
        "correlation_id=nope",
    ] {
        let r = get(&app.router, &format!("/api/v1/events?{q}"), Some(&c)).await;
        check(&api, "searchEvents", &r, StatusCode::BAD_REQUEST);
    }
    let r = get(&app.router, "/api/v1/events?limit=500", Some(&c)).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn filter_by_type_exact_and_prefix() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "type=video.probed").await, ["2"]);
    assert_eq!(
        ids(&app, &c, "type=video.probed&type=video.ingested&order=asc").await,
        ["1", "2", "3"]
    );
    assert_eq!(ids(&app, &c, "type=encode.*").await, ["5", "4"]);
    assert_eq!(
        ids(&app, &c, "type=encode.*&type=video.probed&order=asc").await,
        ["2", "4", "5"]
    );
    assert!(ids(&app, &c, "type=encode").await.is_empty());
}

#[tokio::test]
async fn filter_by_service_and_source() {
    let (app, c) = seeded().await;
    assert_eq!(
        ids(&app, &c, "service=analyzer&order=asc").await,
        ["1", "2", "3"]
    );
    assert_eq!(ids(&app, &c, "service=encoder").await, ["5", "4"]);
    assert!(ids(&app, &c, "service=analyz").await.is_empty());
    assert_eq!(ids(&app, &c, "source=analyzer%40nas-02").await, ["3"]);
}

#[tokio::test]
async fn filter_by_video_id_and_correlation_id() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "video_id=1&order=asc").await, ["1", "2", "4"]);
    assert_eq!(ids(&app, &c, "video_id=2").await, ["5", "3"]);
    assert!(ids(&app, &c, "video_id=99").await.is_empty());
    assert_eq!(
        ids(&app, &c, &format!("correlation_id={}", ulid(2000))).await,
        ["5", "3"]
    );
    // Widerspruch → leer.
    assert!(
        ids(
            &app,
            &c,
            &format!("video_id=1&correlation_id={}", ulid(2000))
        )
        .await
        .is_empty()
    );
    assert_eq!(
        ids(
            &app,
            &c,
            &format!("video_id=1&correlation_id={}&type=video.probed", ulid(1000))
        )
        .await,
        ["2"]
    );
}

#[tokio::test]
async fn filter_by_time_range() {
    let (app, c) = seeded().await;
    assert_eq!(
        ids(
            &app,
            &c,
            "from=2026-01-01T00:00:02Z&to=2026-01-02T00:00:00Z&order=asc"
        )
        .await,
        ["2", "3", "4"]
    );
    // Zeitzonen-Offset wird nach UTC umgerechnet.
    assert_eq!(
        ids(&app, &c, "from=2026-01-02T01:00:00%2B01:00").await,
        ["5"]
    );
}

#[tokio::test]
async fn filter_by_payload_text() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "q=sommer").await, ["1"]);
    assert_eq!(ids(&app, &c, "q=100%25").await, ["5"]);
    assert!(
        ids(&app, &c, "q=%25").await.len() == 1,
        "`%` is matched literally"
    );
    assert!(ids(&app, &c, "q=gibtsnicht").await.is_empty());
}

#[tokio::test]
async fn order_asc_desc() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "order=asc").await, ["1", "2", "3", "4", "5"]);
    assert_eq!(ids(&app, &c, "order=desc").await, ["5", "4", "3", "2", "1"]);
    assert_eq!(ids(&app, &c, "").await, ["5", "4", "3", "2", "1"]);
}

#[tokio::test]
async fn get_event_roundtrip_envelope() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    let r = get(
        &app.router,
        &format!("/api/v1/events/{}", ulid(1)),
        Some(&c),
    )
    .await;
    let e = check(&api, "getEvent", &r, StatusCode::OK);
    assert_eq!(e["type"], "video.ingested");
    assert_eq!(e["source"], "analyzer@nas-01");
    assert_eq!(e["subject"], "video/1");
    assert_eq!(e["correlation_id"], ulid(1000));
    assert!(e.get("causation_id").is_none());
    assert_eq!(e["data"]["name"], "Sommer.mp4");
    // Event ohne Subject: Feld entfällt.
    let r = get(
        &app.router,
        &format!("/api/v1/events/{}", ulid(3)),
        Some(&c),
    )
    .await;
    assert!(
        check(&api, "getEvent", &r, StatusCode::OK)
            .get("subject")
            .is_none()
    );
}

#[tokio::test]
async fn get_unknown_event_404_and_bad_id_400() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    let r = get(
        &app.router,
        &format!("/api/v1/events/{}", ulid(99)),
        Some(&c),
    )
    .await;
    check(&api, "getEvent", &r, StatusCode::NOT_FOUND);
    let r = get(&app.router, "/api/v1/events/not-a-ulid", Some(&c)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.header("content-type"), Some("application/problem+json"));
}
