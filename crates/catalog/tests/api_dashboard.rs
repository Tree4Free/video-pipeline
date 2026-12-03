mod support;

use axum::http::StatusCode;
use chrono::{Duration, SecondsFormat, Utc};
use support::*;
use ulid::Ulid;
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::videos::{self, EncodeInfo, EncodeStatus, MediaInfo, NewVideo, VideoStatus};

fn ago(d: Duration) -> String {
    (Utc::now() - d).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn event(n: u64, ty: &str, corr: &str, time: String, data: &str) -> EventRecord {
    EventRecord {
        id: Ulid::from_parts(1_700_000_000_000 + n, 0).to_string(),
        r#type: ty.into(),
        version: 1,
        source: "x@h".into(),
        time,
        subject: None,
        correlation_id: Some(corr.into()),
        causation_id: None,
        data: data.into(),
    }
}

/// Drei abgelegte Videos (vor 2 h, 3 d, 20 d), ein Reject vor 2 h, ein Video in der Kodierung.
async fn seeded() -> (TestApp, String) {
    let app = test_app();
    app.writer
        .call(|conn| {
            let specs = [
                ("a", Duration::hours(2), 1000, 400),
                ("b", Duration::days(3), 2000, 500),
                ("c", Duration::days(20), 3000, 1000),
            ];
            for (i, (name, age, src, out)) in specs.into_iter().enumerate() {
                let corr = Ulid::from_parts(1_600_000_000_000 + i as u64, 0).to_string();
                let id = videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr.clone(),
                        original_name: format!("{name}.mkv"),
                        origin: "manual".into(),
                        origin_ref: None,
                        status: VideoStatus::Stored,
                        sha256_original: format!("sha-{name}"),
                        created_at: ago(age),
                    },
                )?;
                let m = MediaInfo {
                    size_bytes: Some(src),
                    ..Default::default()
                };
                videos::set_source_info(conn, id, &m, None, Some(60.0), "t")?;
                let r = MediaInfo {
                    size_bytes: Some(out),
                    ..Default::default()
                };
                videos::set_encode_result(conn, id, &r, &EncodeInfo::default(), "t")?;
                events::insert(
                    conn,
                    &event(
                        10 + i as u64,
                        "verify.completed",
                        &corr,
                        ago(age + Duration::minutes(5)),
                        r#"{"encode_seconds":100}"#,
                    ),
                )?;
                events::insert(
                    conn,
                    &event(20 + i as u64, "sort.completed", &corr, ago(age), "{}"),
                )?;
            }
            let corr = Ulid::from_parts(1_600_000_000_100, 0).to_string();
            let id = videos::insert(
                conn,
                &NewVideo {
                    correlation_id: corr.clone(),
                    original_name: "d.mkv".into(),
                    origin: "manual".into(),
                    origin_ref: None,
                    status: VideoStatus::Encoding,
                    sha256_original: "sha-d".into(),
                    created_at: ago(Duration::hours(1)),
                },
            )?;
            videos::set_status(
                conn,
                id,
                VideoStatus::Encoding,
                "2026-01-01T00:00:00.000Z",
                None,
            )?;
            events::insert(
                conn,
                &event(30, "video.rejected", &corr, ago(Duration::hours(2)), "{}"),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let cookie = login(&app.router).await;
    (app, cookie)
}

#[tokio::test]
async fn dashboard_values() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/dashboard", Some(&c)).await;
    let b = check(&api, "getDashboard", &r, StatusCode::OK);
    assert_eq!(b["window"], "24h");
    assert_eq!(
        b["queues"],
        serde_json::json!([{"status":"ENCODING","count":1,"oldest_since":"2026-01-01T00:00:00.000Z"}])
    );
    assert_eq!(b["throughput"]["videos_stored"], 1);
    assert_eq!(b["throughput"]["bytes_in"], 1000);
    assert_eq!(b["throughput"]["seconds_encoded"], 100.0);
    assert_eq!(b["storage_saved_bytes"], 600 + 1500 + 2000);
    // 1 Reject, 1 abgelegt im Fenster.
    assert_eq!(b["error_rate"], 0.5);
    assert_eq!(b["active_encodes"], serde_json::json!([]));
    assert_eq!(b["open_duplicates"], 0);
    assert!(b["stalled_count"].as_u64().is_some());
}

async fn stalled_count(app: &TestApp, c: &str) -> serde_json::Value {
    let r = get(&app.router, "/api/v1/dashboard", Some(c)).await;
    check(&OpenApi::load(), "getDashboard", &r, StatusCode::OK)["stalled_count"].clone()
}

#[tokio::test]
async fn dashboard_stalled_count_uses_shared_policy() {
    let (app, c) = seeded().await;
    // Default rules: the encoding video's last event is only 2 h old.
    assert_eq!(stalled_count(&app, &c).await, 0);
    let cfg = |v: serde_json::Value| -> vp_common::generated::CatalogConfig {
        serde_json::from_value(serde_json::json!({ "stuck_jobs": v })).unwrap()
    };
    app.stuck_policy.apply_config(&cfg(
        serde_json::json!({"default_timeout_s": 60, "state_timeouts_s": {"ENCODING": 60}}),
    ));
    assert_eq!(stalled_count(&app, &c).await, 1);
    app.stuck_policy.apply_config(&cfg(
        serde_json::json!({"default_timeout_s": 60, "state_timeouts_s": {"ENCODING": 60}, "ignored_states": ["ENCODING"]}),
    ));
    assert_eq!(stalled_count(&app, &c).await, 0);
}

#[tokio::test]
async fn dashboard_window_variants() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    for (w, stored, rate) in [
        ("1h", 0, 0.0),
        ("24h", 1, 0.5),
        ("7d", 2, 1.0 / 3.0),
        ("30d", 3, 0.25),
    ] {
        let r = get(
            &app.router,
            &format!("/api/v1/dashboard?window={w}"),
            Some(&c),
        )
        .await;
        let b = check(&api, "getDashboard", &r, StatusCode::OK);
        assert_eq!(b["window"], w);
        assert_eq!(b["throughput"]["videos_stored"], stored, "{w}");
        assert!(
            (b["error_rate"].as_f64().unwrap() - rate).abs() < 1e-9,
            "{w}"
        );
    }
}

#[tokio::test]
async fn dashboard_empty_error_rate_zero() {
    let app = test_app();
    let c = login(&app.router).await;
    let r = get(&app.router, "/api/v1/dashboard", Some(&c)).await;
    let b = check(&OpenApi::load(), "getDashboard", &r, StatusCode::OK);
    assert_eq!(b["error_rate"], 0.0);
    assert_eq!(b["queues"], serde_json::json!([]));
}

#[tokio::test]
async fn dashboard_bad_window_and_auth() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/dashboard?window=2h", Some(&c)).await;
    check(&api, "getDashboard", &r, StatusCode::BAD_REQUEST);
    let r = get(&app.router, "/api/v1/dashboard", None).await;
    check(&api, "getDashboard", &r, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn dashboard_lists_encode_queues_apart_from_the_sort_queue() {
    let (app, c) = seeded().await;
    app.writer
        .call(|conn| {
            videos::set_encode_status(
                conn,
                1,
                EncodeStatus::Queued,
                None,
                "2026-02-01T00:00:00.000Z",
                None,
            )?;
            videos::set_encode_status(
                conn,
                2,
                EncodeStatus::Queued,
                None,
                "2026-02-02T00:00:00.000Z",
                None,
            )?;
            videos::set_encode_status(
                conn,
                3,
                EncodeStatus::Encoding,
                None,
                "2026-02-03T00:00:00.000Z",
                None,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let r = get(&app.router, "/api/v1/dashboard", Some(&c)).await;
    let b = check(&OpenApi::load(), "getDashboard", &r, StatusCode::OK);
    assert_eq!(
        b["encode_queues"],
        serde_json::json!([
            {"encode_status": "ENCODING", "count": 1, "oldest_since": "2026-02-03T00:00:00.000Z"},
            {"encode_status": "QUEUED", "count": 2, "oldest_since": "2026-02-01T00:00:00.000Z"},
        ])
    );
    // The video status queue is untouched by the encode status.
    assert_eq!(b["queues"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn dashboard_encode_queues_empty_by_default() {
    let (app, c) = seeded().await;
    let r = get(&app.router, "/api/v1/dashboard", Some(&c)).await;
    let b = check(&OpenApi::load(), "getDashboard", &r, StatusCode::OK);
    assert_eq!(b["encode_queues"], serde_json::json!([]));
}
