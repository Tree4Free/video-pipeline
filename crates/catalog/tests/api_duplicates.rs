mod support;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use support::*;
use ulid::Ulid;
use vp_catalog::api::recheck::QueryRecheck;
use vp_catalog::db::duplicates::{self, DuplicateStatus, NewDuplicate};
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::frames::{self, VpdqFrame};
use vp_catalog::db::videos::{self, MediaInfo, NewVideo, VideoStatus};
use vp_common::generated::{
    MatcherRecheckRequestV1, MatcherRecheckResponseV1, QualityComparison,
    QualityComparisonCriteriaItem, QualityComparisonCriteriaItemResult, QualityComparisonCriterion,
};
use vp_common::nats::query::{MockQueryClient, QueryError};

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
    seeded_with(test_app()).await
}

async fn seeded_with(app: TestApp) -> (TestApp, String, Vec<i64>) {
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
            // Stored exactly as the projection does (event-schema shape).
            let item = |criterion, new_value, existing_value, result, weight| {
                QualityComparisonCriteriaItem {
                    criterion,
                    existing_value,
                    new_value,
                    result,
                    weight: Some(weight),
                }
            };
            let stored = QualityComparison {
                criteria: vec![
                    item(
                        QualityComparisonCriterion::Resolution,
                        2_073_600.0,
                        921_600.0,
                        QualityComparisonCriteriaItemResult::NewBetter,
                        16.0,
                    ),
                    item(
                        QualityComparisonCriterion::Duration,
                        60.0,
                        60.0,
                        QualityComparisonCriteriaItemResult::Equal,
                        8.0,
                    ),
                    item(
                        QualityComparisonCriterion::ColorDepth,
                        10.0,
                        8.0,
                        QualityComparisonCriteriaItemResult::NewBetter,
                        4.0,
                    ),
                    item(
                        QualityComparisonCriterion::EffectiveQuality,
                        0.1,
                        0.2,
                        QualityComparisonCriteriaItemResult::ExistingBetter,
                        2.0,
                    ),
                    item(
                        QualityComparisonCriterion::Audio,
                        2.0,
                        2.0,
                        QualityComparisonCriteriaItemResult::Equal,
                        1.0,
                    ),
                ],
                decisive_criterion: Some(QualityComparisonCriterion::Resolution),
                new_is_better: true,
            };
            a.comparison = Some(serde_json::to_string(&stored).unwrap());
            a.thresholds = Some(json!({"distance_tolerance": 31, "min_match_pct": 70}).to_string());
            let d1 = duplicates::insert(conn, &a)?;
            let d2 = duplicates::insert(conn, &nd(v[2], v[1], "exact"))?;
            duplicates::resolve(
                conn,
                d2,
                DuplicateStatus::Replaced,
                "admin",
                "2026-03-03T00:00:00.000Z",
            )?;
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
    assert!(b["comparison"].get("decisive_criterion").is_none());
    let crit = b["comparison"]["criteria"].as_array().unwrap();
    assert_eq!(crit.len(), 5);
    assert_eq!(crit[0]["name"], "resolution");
    assert_eq!(crit[0]["winner"], "new");
    assert_eq!(crit[0]["new_value"], json!({"width": 1920, "height": 1080}));
    assert_eq!(crit[2]["name"], "bit_depth_hdr");
    assert_eq!(crit[3]["winner"], "existing");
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
    let r = get(&app.router, "/api/v1/duplicates/abc", Some(&c)).await;
    check(&api, "getDuplicate", &r, StatusCode::BAD_REQUEST);
    let r = get(&app.router, "/api/v1/duplicates/1", None).await;
    check(&api, "getDuplicate", &r, StatusCode::UNAUTHORIZED);
    let r = get(&app.router, "/api/v1/duplicates", None).await;
    check(&api, "listDuplicates", &r, StatusCode::UNAUTHORIZED);
}

// ───────────────────────────── POST /duplicates/recheck ─────────────────────────────

const RECHECK_SUBJECT: &str = "vp.matcher.recheck";

fn vid(i: u64) -> String {
    Ulid::from_parts(1_600_000_000_000 + i, 0).to_string()
}

fn eff() -> Value {
    json!({"distance_tolerance": 31, "quality_tolerance": 50, "match_percent_duplicate": 80.0,
           "match_percent_partial": 80.0, "candidate_min_hits": 8})
}

fn cand(video: &str, ty: &str, q: f64, t: f64) -> Value {
    json!({"video_id": video, "match_type": ty, "query_match_pct": q, "target_match_pct": t})
}

/// Matcher-Antwort: `results` = [(Video, Kandidaten)].
fn matcher_reply(
    results: Vec<(String, Vec<Value>)>,
    missing: Vec<String>,
) -> MatcherRecheckResponseV1 {
    serde_json::from_value(json!({
        "thresholds": eff(),
        "results": results.into_iter()
            .map(|(v, c)| json!({"video_id": v, "candidates": c}))
            .collect::<Vec<_>>(),
        "missing": missing,
    }))
    .unwrap()
}

fn recheck_app(mock: &MockQueryClient) -> TestApp {
    test_app_with_recheck(Arc::new(QueryRecheck(mock.clone())))
}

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

fn find<'a>(b: &'a Value, duplicate_id: Option<i64>, other: &str) -> &'a Value {
    b["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| {
            p["other_video_id"] == other
                && p.get("duplicate_id").and_then(Value::as_i64) == duplicate_id
        })
        .unwrap_or_else(|| panic!("no pair {duplicate_id:?}/{other} in {b}"))
}

#[tokio::test]
async fn recheck_mixed_changes() {
    // d1 = (v0 neu, v1), d2 = (v2, v1) REPLACED, d3 = (v2, v0). Offen: d1, d3.
    let (x, mock) = (vid(9), MockQueryClient::new());
    let mock = mock.with_response::<MatcherRecheckRequestV1>(matcher_reply(
        vec![
            (
                vid(0),
                vec![
                    cand(&vid(1), "perceptual", 85.0, 80.0), // d1 geändert
                    cand(&x, "partial", 90.0, 10.0),         // neu
                    cand(&vid(2), "partial", 98.5, 80.0),    // Gegenseite von d3: nicht „neu“
                ],
            ),
            (
                vid(2),
                vec![cand(&vid(1), "exact", 100.0, 100.0)], // d2 ist entschieden: nicht „neu“
            ), // d3 entfällt
        ],
        vec![],
    ));
    let (app, c, i) = seeded_with(recheck_app(&mock)).await;

    let b = recheck(&app, Some(&c), Some(json!({})), StatusCode::OK).await;

    assert_eq!(b["truncated"], false);
    assert_eq!(b["thresholds"], eff());
    assert_eq!(b["pairs"].as_array().unwrap().len(), 3, "{b}");
    let d1 = find(&b, Some(i[0]), &vid(1));
    assert_eq!(d1["change"], "changed");
    assert_eq!(d1["video_id"], vid(0));
    assert_eq!(d1["before"]["query_match_pct"], 98.5);
    assert_eq!(d1["after"]["query_match_pct"], 85.0);
    let d3 = find(&b, Some(i[2]), &vid(0));
    assert_eq!(d3["change"], "dropped");
    assert!(d3.get("after").is_none());
    let added = find(&b, None, &x);
    assert_eq!(added["change"], "added");
    assert!(added.get("before").is_none());
    assert_eq!(mock.calls(RECHECK_SUBJECT), 1);
}

#[tokio::test]
async fn recheck_unchanged_within_tolerance() {
    let mock = MockQueryClient::new().with_response::<MatcherRecheckRequestV1>(matcher_reply(
        vec![
            (vid(0), vec![cand(&vid(1), "perceptual", 98.54, 80.0)]),
            (vid(2), vec![cand(&vid(0), "partial", 98.5, 80.0)]),
        ],
        vec![],
    ));
    let (app, c, i) = seeded_with(recheck_app(&mock)).await;
    let b = recheck(
        &app,
        Some(&c),
        Some(json!({"thresholds": {"distance_tolerance": 24}, "duplicate_ids": [i[0], i[2]]})),
        StatusCode::OK,
    )
    .await;
    let changes: Vec<_> = b["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["change"].clone())
        .collect();
    assert_eq!(changes, ["unchanged", "unchanged"], "{b}");
}

#[tokio::test]
async fn recheck_accepts_distance_tolerance_upper_bound() {
    let mock = MockQueryClient::new().with_response::<MatcherRecheckRequestV1>(matcher_reply(
        vec![(vid(0), vec![cand(&vid(1), "perceptual", 98.54, 80.0)])],
        vec![],
    ));
    let (app, c, i) = seeded_with(recheck_app(&mock)).await;
    recheck(
        &app,
        Some(&c),
        Some(json!({"thresholds": {"distance_tolerance": 255}, "duplicate_ids": [i[0]]})),
        StatusCode::OK,
    )
    .await;
}

#[tokio::test]
async fn recheck_missing_video_drops_its_pairs() {
    let mock = MockQueryClient::new().with_response::<MatcherRecheckRequestV1>(matcher_reply(
        vec![(vid(2), vec![cand(&vid(0), "partial", 98.5, 80.0)])],
        vec![vid(0)],
    ));
    let (app, c, i) = seeded_with(recheck_app(&mock)).await;
    let b = recheck(&app, Some(&c), Some(json!({})), StatusCode::OK).await;
    assert_eq!(find(&b, Some(i[0]), &vid(1))["change"], "dropped");
    assert_eq!(find(&b, Some(i[2]), &vid(0))["change"], "unchanged");
}

#[tokio::test]
async fn recheck_unknown_duplicate_id_is_404() {
    let mock = MockQueryClient::new();
    let (app, c, _) = seeded_with(recheck_app(&mock)).await;
    recheck(
        &app,
        Some(&c),
        Some(json!({"duplicate_ids": [9999]})),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(mock.calls(RECHECK_SUBJECT), 0);
}

#[tokio::test]
async fn recheck_matcher_errors_map_to_status() {
    for (error, status) in [
        (
            QueryError::Timeout {
                subject: RECHECK_SUBJECT.into(),
            },
            StatusCode::GATEWAY_TIMEOUT,
        ),
        (
            QueryError::NoResponders {
                subject: RECHECK_SUBJECT.into(),
            },
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            QueryError::Service {
                subject: RECHECK_SUBJECT.into(),
                code: 400,
                message: "bad thresholds".into(),
            },
            StatusCode::BAD_REQUEST,
        ),
        (
            QueryError::Service {
                subject: RECHECK_SUBJECT.into(),
                code: 500,
                message: "boom".into(),
            },
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        let mock = MockQueryClient::new().with_error(RECHECK_SUBJECT, error);
        let (app, c, _) = seeded_with(recheck_app(&mock)).await;
        recheck_status(&app, &c, status).await;
    }
}

async fn recheck_status(app: &TestApp, c: &str, status: StatusCode) {
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/duplicates/recheck",
        Some(c),
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, status, "{}", r.text());
    // 400/503/504 sind dokumentiert; 500 steht nicht im Vertrag, ist aber problem+json.
    assert_problem(&r, status);
    if status != StatusCode::INTERNAL_SERVER_ERROR {
        OpenApi::load().validate_response("recheckDuplicates", status.as_u16(), &r.json());
    }
}

#[tokio::test]
async fn recheck_without_nats_is_503() {
    let (app, c, _) = seeded().await;
    recheck_status(&app, &c, StatusCode::SERVICE_UNAVAILABLE).await;
}

#[tokio::test]
async fn recheck_without_open_pairs_skips_the_query() {
    let mock = MockQueryClient::new();
    let app = recheck_app(&mock);
    let c = login(&app.router).await;
    let b = recheck(
        &app,
        Some(&c),
        Some(json!({"thresholds": {"distance_tolerance": 10}})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(b["pairs"], json!([]));
    assert_eq!(b["truncated"], false);
    assert_eq!(b["thresholds"]["distance_tolerance"], 10);
    assert_eq!(mock.calls(RECHECK_SUBJECT), 0);
}

#[tokio::test]
async fn recheck_truncates_at_100_videos() {
    let mock = MockQueryClient::new();
    let app = recheck_app(&mock);
    let ulids: Vec<String> = app
        .writer
        .call(|conn| {
            let mut v = Vec::new();
            for i in 0..102u64 {
                let corr = Ulid::from_parts(1_700_000_000_000 + i, 0).to_string();
                let id = videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr.clone(),
                        original_name: format!("{i}.mkv"),
                        origin: "manual".into(),
                        origin_ref: None,
                        status: VideoStatus::Duplicate,
                        sha256_original: format!("sha-{i}"),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                    },
                )?;
                v.push((id, corr));
            }
            // 101 neue Videos, alle gegen Video 101 als Bestand.
            for (id, _) in &v[..101] {
                duplicates::insert(conn, &nd(*id, v[101].0, "perceptual"))?;
            }
            Ok(v.into_iter().map(|(_, c)| c).collect())
        })
        .await
        .unwrap();
    let results = ulids[..100].iter().map(|v| (v.clone(), vec![])).collect();
    // Der Mock ist geteilt: die Antwort gilt auch für die bereits gebaute App.
    let mock = mock.with_response::<MatcherRecheckRequestV1>(matcher_reply(results, vec![]));
    let c = login(&app.router).await;
    let b = recheck(&app, Some(&c), Some(json!({})), StatusCode::OK).await;
    assert_eq!(b["truncated"], true);
    assert_eq!(b["pairs"].as_array().unwrap().len(), 100);
    assert_eq!(mock.calls(RECHECK_SUBJECT), 1);
}

#[tokio::test]
async fn recheck_invalid_body_is_400() {
    let (app, c, _) = seeded().await;
    let too_many: Vec<i64> = (1..=101).collect();
    for body in [
        json!({"thresholds": {"distance_tolerance": 256}}),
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

async fn detail_with_comparison(raw: &str) -> Value {
    let (app, c, _) = seeded().await;
    let raw = raw.to_owned();
    let id = app
        .writer
        .call(move |conn| {
            let mut n = nd(1, 3, "perceptual");
            n.comparison = Some(raw);
            duplicates::insert(conn, &n)
        })
        .await
        .unwrap();
    let r = get(&app.router, &format!("/api/v1/duplicates/{id}"), Some(&c)).await;
    check(&OpenApi::load(), "getDuplicate", &r, StatusCode::OK)
}

#[tokio::test]
async fn detail_legacy_api_shaped_comparison_passes_through() {
    let legacy = json!({"new_is_better": true, "criteria": [
        {"name": "resolution", "new_value": 1080, "existing_value": 720, "winner": "new"}]});
    let b = detail_with_comparison(&legacy.to_string()).await;
    assert_eq!(b["comparison"], legacy);
}

#[tokio::test]
async fn detail_malformed_comparison_is_null() {
    for raw in ["not json", r#"{"foo":1}"#] {
        let b = detail_with_comparison(raw).await;
        assert!(b["comparison"].is_null(), "{raw}");
    }
}
