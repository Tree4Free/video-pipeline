mod support;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use support::*;
use ulid::Ulid;
use vp_catalog::db::duplicates::{self, DuplicateStatus, NewDuplicate};
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::frames::{self, VpdqFrame};
use vp_catalog::db::videos::{self, MediaInfo, NewVideo, VideoStatus};

fn frame(n: i64, t: f64) -> VpdqFrame {
    let mut h = [0u8; 32];
    h[(n % 32) as usize] = 0xFF;
    h[((n * 5) % 32) as usize] ^= 0xA5;
    h[31 - (n % 7) as usize] ^= n as u8;
    VpdqFrame {
        frame_number: n,
        timestamp_s: t,
        quality: 100,
        pdq_hash: h,
    }
}

fn nd(video_id: i64, existing_id: i64, ty: &str) -> NewDuplicate {
    NewDuplicate {
        video_id,
        existing_id,
        match_type: ty.into(),
        query_match_pct: Some(98.5),
        target_match_pct: Some(80.0),
        new_is_better: Some(true),
        comparison: None,
        thresholds: None,
    }
}

/// Videos 1 (neu), 2 (Bestand), 3; Fälle d1 (perceptual, OPEN, mit Details), d2 (exact, REPLACED),
/// d3 (partial, OPEN).
async fn seeded() -> (TestApp, String, Vec<i64>) {
    let app = test_app();
    let ids = app
        .writer
        .call(|conn| {
            let mut v = Vec::new();
            for (i, name) in ["new", "old", "third"].into_iter().enumerate() {
                let corr = Ulid::from_parts(1_600_000_000_000 + i as u64, 0).to_string();
                let id = videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr,
                        original_name: format!("{name}.mkv"),
                        origin: "manual".into(),
                        origin_ref: None,
                        status: VideoStatus::Duplicate,
                        sha256_original: format!("sha-{name}"),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                    },
                )?;
                let m = MediaInfo {
                    container: Some("matroska".into()),
                    video_codec: Some("h264".into()),
                    audio_codecs: Some(r#"["aac"]"#.into()),
                    size_bytes: Some(1000 * (i as i64 + 1)),
                    width: Some(1920),
                    height: Some(1080),
                    ..Default::default()
                };
                videos::set_source_info(conn, id, &m, Some("HDR10"), Some(61.5), "t")?;
                v.push(id);
            }
            // Gleiche Frames, Zeitstempel um 5 s verschoben.
            let new: Vec<_> = (0..30).map(|n| frame(n, n as f64 + 5.0)).collect();
            let old: Vec<_> = (0..30).map(|n| frame(n, n as f64)).collect();
            frames::replace_for_video(conn, v[0], &new)?;
            frames::replace_for_video(conn, v[1], &old)?;
            events::insert(
                conn,
                &EventRecord {
                    id: Ulid::from_parts(1_700_000_000_000, 0).to_string(),
                    r#type: "video.duplicate_detected".into(),
                    version: 1,
                    source: "analyzer@h".into(),
                    time: "2026-02-02T02:02:02.000Z".into(),
                    subject: None,
                    correlation_id: Some(Ulid::from_parts(1_600_000_000_000, 0).to_string()),
                    causation_id: None,
                    data: "{}".into(),
                },
            )?;
            let mut a = nd(v[0], v[1], "perceptual");
            a.comparison = Some(
                json!({"new_is_better": true, "criteria": [
                    {"name": "resolution", "new_value": 1080, "existing_value": 720, "winner": "new"}
                ]})
                .to_string(),
            );
            a.thresholds = Some(json!({"distance_tolerance": 31, "min_match_pct": 70}).to_string());
            let d1 = duplicates::insert(conn, &a)?;
            let d2 = duplicates::insert(conn, &nd(v[2], v[1], "exact"))?;
            duplicates::resolve(conn, d2, DuplicateStatus::Replaced, "admin", "2026-03-03T00:00:00.000Z")?;
            let d3 = duplicates::insert(conn, &nd(v[2], v[0], "partial"))?;
            Ok(vec![d1, d2, d3])
        })
        .await
        .unwrap();
    let c = login(&app.router).await;
    (app, c, ids)
}

fn ids(b: &Value) -> Vec<i64> {
    b["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_i64().unwrap())
        .collect()
}

async fn list(app: &TestApp, c: &str, q: &str, status: StatusCode) -> Value {
    let r = get(&app.router, &format!("/api/v1/duplicates{q}"), Some(c)).await;
    check(&OpenApi::load(), "listDuplicates", &r, status)
}

#[tokio::test]
async fn list_paging() {
    let (app, c, i) = seeded().await;
    // Standard: nur OPEN.
    let b = list(&app, &c, "?limit=1", StatusCode::OK).await;
    assert_eq!(ids(&b), [i[0]]);
    assert_eq!(b["total"], 2);
    let cur = b["next_cursor"].as_str().unwrap();
    let b = list(&app, &c, &format!("?limit=1&cursor={cur}"), StatusCode::OK).await;
    assert_eq!(ids(&b), [i[2]]);
    assert!(b["next_cursor"].is_null());
    list(&app, &c, "?limit=501", StatusCode::BAD_REQUEST).await;
}

#[tokio::test]
async fn filter_status_multi() {
    let (app, c, i) = seeded().await;
    let b = list(&app, &c, "?status=OPEN&status=REPLACED", StatusCode::OK).await;
    assert_eq!(ids(&b), [i[0], i[1], i[2]]);
    let b = list(&app, &c, "?status=REPLACED", StatusCode::OK).await;
    assert_eq!(ids(&b), [i[1]]);
    assert_eq!(b["items"][0]["resolved_by"], "admin");
    list(&app, &c, "?status=NOPE", StatusCode::BAD_REQUEST).await;
}

#[tokio::test]
async fn filter_match_type() {
    let (app, c, i) = seeded().await;
    let b = list(
        &app,
        &c,
        "?status=OPEN&status=REPLACED&match_type=exact",
        StatusCode::OK,
    )
    .await;
    assert_eq!(ids(&b), [i[1]]);
    list(&app, &c, "?match_type=fuzzy", StatusCode::BAD_REQUEST).await;
}

#[tokio::test]
async fn summary_fields() {
    let (app, c, i) = seeded().await;
    let b = list(&app, &c, "", StatusCode::OK).await;
    let first = &b["items"][0];
    assert_eq!(first["id"], i[0]);
    assert_eq!(first["new_video"]["original_name"], "new.mkv");
    assert_eq!(first["existing_video"]["original_name"], "old.mkv");
    assert_eq!(first["detected_at"], "2026-02-02T02:02:02.000Z");
    // Ohne Event: created_at des neuen Videos.
    assert_eq!(b["items"][1]["detected_at"], "2026-01-01T00:00:00.000Z");
}

#[tokio::test]
async fn detail_fields() {
    let (app, c, i) = seeded().await;
    let r = get(
        &app.router,
        &format!("/api/v1/duplicates/{}", i[0]),
        Some(&c),
    )
    .await;
    let b = check(&OpenApi::load(), "getDuplicate", &r, StatusCode::OK);
    assert_eq!(b["comparison"]["new_is_better"], true);
    assert_eq!(b["thresholds"]["distance_tolerance"], 31);
    assert_eq!(b["new_source"]["video_codec"], "h264");
    assert_eq!(b["new_source"]["audio_codecs"], json!(["aac"]));
    assert_eq!(b["new_source"]["hdr"], "HDR10");
    assert_eq!(b["existing_source"]["size_bytes"], 2000);
    let segs = b["matched_segments"].as_array().unwrap();
    assert_eq!(segs.len(), 12);
    for s in segs {
        assert_eq!(
            s["new_t_s"].as_f64().unwrap() - s["existing_t_s"].as_f64().unwrap(),
            5.0
        );
        assert_eq!(s["distance"], 0);
    }
    // Fall ohne comparison/thresholds/Frames.
    let r = get(
        &app.router,
        &format!("/api/v1/duplicates/{}", i[1]),
        Some(&c),
    )
    .await;
    let b = check(&OpenApi::load(), "getDuplicate", &r, StatusCode::OK);
    assert!(b["comparison"].is_null());
    assert_eq!(b["thresholds"], json!({}));
    assert_eq!(b["matched_segments"], json!([]));
}

#[tokio::test]
async fn unknown_400_401() {
    let (app, c, _) = seeded().await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/duplicates/999", Some(&c)).await;
    check(&api, "getDuplicate", &r, StatusCode::NOT_FOUND);
    let r = get(&app.router, "/api/v1/duplicates/0", Some(&c)).await;
    check(&api, "getDuplicate", &r, StatusCode::BAD_REQUEST);
    let r = get(&app.router, "/api/v1/duplicates/1", None).await;
    check(&api, "getDuplicate", &r, StatusCode::UNAUTHORIZED);
    let r = get(&app.router, "/api/v1/duplicates", None).await;
    check(&api, "listDuplicates", &r, StatusCode::UNAUTHORIZED);
}

// ───────────────────────────── POST /duplicates/recheck (Stub bis #166) ─────────────────────────────

async fn recheck(app: &TestApp, c: Option<&str>, body: Option<Value>, status: StatusCode) -> Value {
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/duplicates/recheck",
        c,
        body,
    )
    .await;
    check(&OpenApi::load(), "recheckDuplicates", &r, status)
}

#[tokio::test]
async fn recheck_valid_body_is_501() {
    let (app, c, _) = seeded().await;
    for body in [
        json!({}),
        json!({"thresholds": {"distance_tolerance": 24, "match_percent_duplicate": 85.5}}),
        json!({"thresholds": {}, "duplicate_ids": [1, 2]}),
    ] {
        recheck(&app, Some(&c), Some(body), StatusCode::NOT_IMPLEMENTED).await;
    }
}

#[tokio::test]
async fn recheck_invalid_body_is_400() {
    let (app, c, _) = seeded().await;
    let too_many: Vec<i64> = (1..=101).collect();
    for body in [
        json!({"thresholds": {"distance_tolerance": 257}}),
        json!({"thresholds": {"quality_tolerance": 101}}),
        json!({"thresholds": {"match_percent_duplicate": 100.5}}),
        json!({"thresholds": {"match_percent_partial": -1}}),
        json!({"thresholds": {"candidate_min_hits": 0}}),
        // erfordert neues Hashing, darum nicht änderbar
        json!({"thresholds": {"sample_interval_s": 1.0}}),
        json!({"thresholds": {"frame_dedupe_distance": 10}}),
        json!({"duplicate_ids": []}),
        json!({"duplicate_ids": [0]}),
        json!({"duplicate_ids": [1, 1]}),
        json!({"duplicate_ids": too_many}),
        json!({"unexpected": 1}),
    ] {
        recheck(&app, Some(&c), Some(body), StatusCode::BAD_REQUEST).await;
    }
    // kein JSON
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/duplicates/recheck",
        Some(&c),
        None,
    )
    .await;
    check(
        &OpenApi::load(),
        "recheckDuplicates",
        &r,
        StatusCode::BAD_REQUEST,
    );
}

#[tokio::test]
async fn recheck_requires_session() {
    let (app, _, _) = seeded().await;
    recheck(&app, None, Some(json!({})), StatusCode::UNAUTHORIZED).await;
}

#[tokio::test]
async fn recheck_route_does_not_shadow_detail() {
    let (app, c, i) = seeded().await;
    // GET auf die statische Route: Methode nicht erlaubt, nicht „Fall `recheck`“.
    let r = get(&app.router, "/api/v1/duplicates/recheck", Some(&c)).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{}", r.text());
    // Detailroute funktioniert weiter.
    let r = get(
        &app.router,
        &format!("/api/v1/duplicates/{}", i[0]),
        Some(&c),
    )
    .await;
    check(&OpenApi::load(), "getDuplicate", &r, StatusCode::OK);
}
