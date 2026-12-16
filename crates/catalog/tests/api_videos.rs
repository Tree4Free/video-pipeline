mod support;

use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::Value;
use support::*;
use ulid::Ulid;
use vp_catalog::db::artists::{self, NewArtist};
use vp_catalog::db::duplicates::{self, NewDuplicate};
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::rejects::{self, NewReject};
use vp_catalog::db::sort_info::{self, SortInfo};
use vp_catalog::db::videos::{self, EncodeInfo, EncodeStatus, MediaInfo, NewVideo, VideoStatus};

fn corr(n: u64) -> String {
    Ulid::from_parts(1_700_000_000_000 + n, 0).to_string()
}

fn eid(n: u64) -> String {
    Ulid::from_parts(1_800_000_000_000 + n, 0).to_string()
}

const RECENT: &str = "2099-01-01T00:00:00.000Z";

/// Fünf Videos (ids 1..=5, in dieser Reihenfolge angelegt), siehe Kommentare.
async fn seeded() -> (TestApp, String) {
    seed(test_app()).await
}

async fn seeded_media(root: &std::path::Path) -> (TestApp, String) {
    seed(test_app_with_storage(root)).await
}

async fn seed(app: TestApp) -> (TestApp, String) {
    app.writer
        .call(|conn| {
            let add = |n: u64, name: &str, origin: &str, status, created: &str| {
                let id = videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr(n),
                        original_name: name.into(),
                        origin: origin.into(),
                        origin_ref: None,
                        status,
                        sha256_original: format!("{n:064x}"),
                        created_at: created.into(),
                    },
                )?;
                Ok::<_, vp_catalog::db::DbError>(id)
            };
            // 1: gespeichert, AV1-Ergebnis, HDR-Quelle, Künstlerin, Warnung.
            let v1 = add(
                1,
                "alpha.mkv",
                "manual",
                VideoStatus::Stored,
                "2026-01-01T00:00:00.000Z",
            )?;
            // 2: hängt im Encoding (altes Event).
            let v2 = add(
                2,
                "beta.mkv",
                "download",
                VideoStatus::Encoding,
                "2026-01-02T00:00:00.000Z",
            )?;
            // 3: offenes Duplikat zu 1.
            let v3 = add(
                3,
                "gamma.mkv",
                "manual",
                VideoStatus::Duplicate,
                "2026-01-03T00:00:00.000Z",
            )?;
            // 4: offener Reject.
            let v4 = add(
                4,
                "delta.mkv",
                "manual",
                VideoStatus::Rejected,
                "2026-01-04T00:00:00.000Z",
            )?;
            // 5: von 1 ersetzt.
            let v5 = add(
                5,
                "eps.mkv",
                "manual",
                VideoStatus::Replaced,
                "2026-01-05T00:00:00.000Z",
            )?;

            let src = |codec: &str, h, audio: &str| MediaInfo {
                video_codec: Some(codec.into()),
                audio_codecs: Some(audio.into()),
                height: Some(h),
                width: Some(h * 16 / 9),
                size_bytes: Some(5000),
                container: Some("matroska".into()),
                audio_channels: Some(6),
                audio_bitrate: Some(384_000),
                video_bitrate: Some(4_488_000),
                ..Default::default()
            };
            videos::set_source_info(
                conn,
                v1,
                &src("hevc", 2160, "aac,opus"),
                Some("HDR10"),
                Some(120.0),
                "t",
            )?;
            videos::set_source_info(
                conn,
                v2,
                &src("h264", 720, r#"["aac"]"#),
                Some("sdr"),
                Some(30.0),
                "t",
            )?;
            videos::set_encode_result(
                conn,
                v1,
                &MediaInfo {
                    video_codec: Some("av1".into()),
                    height: Some(1080),
                    width: Some(1920),
                    size_bytes: Some(1000),
                    ..Default::default()
                },
                &EncodeInfo {
                    encode_profile: Some("av1-slow".into()),
                    encode_settings: Some(r#"{"crf":28}"#.into()),
                    encoded_on: Some("macmini".into()),
                    encode_seconds: Some(42.5),
                },
                "t",
            )?;
            videos::set_stored(
                conn,
                v1,
                Some("library/L/Lena - Alpha.mp4"),
                Some(&"b".repeat(64)),
                "t",
            )?;
            videos::set_warnings(
                conn,
                v1,
                Some(r#"[{"code":"SUBS","message":"Untertitel verworfen"}]"#),
                "t",
            )?;
            videos::set_replaced_by(conn, v5, Some(v1), "t")?;

            let lena = artists::insert(
                conn,
                &NewArtist {
                    name: "Lena Muster".into(),
                    match_key: "lena muster".into(),
                    source: "manual".into(),
                    created_at: "t".into(),
                },
            )?;
            sort_info::upsert(
                conn,
                &SortInfo {
                    video_id: v1,
                    artist_id: Some(lena),
                    title: "Alpha".into(),
                    rule: "parent_folder".into(),
                    suggested_artist_id: None,
                },
            )?;
            duplicates::insert(
                conn,
                &NewDuplicate {
                    video_id: v3,
                    existing_id: v1,
                    match_type: "perceptual".into(),
                    query_match_pct: Some(90.0),
                    target_match_pct: Some(80.0),
                    new_is_better: Some(false),
                    comparison: None,
                    thresholds: None,
                },
            )?;
            rejects::insert(
                conn,
                &NewReject {
                    video_id: Some(v4),
                    file_path: "rejects/x.mkv".into(),
                    reason_code: "too_small".into(),
                    reason_detail: None,
                    service: "analyzer".into(),
                    event_id: None,
                    created_at: "t".into(),
                },
            )?;

            let ev = |n: u64, c: u64, ty: &str, time: &str, data: &str| EventRecord {
                id: eid(n),
                r#type: ty.into(),
                version: 1,
                source: "analyzer@nas-01".into(),
                time: time.into(),
                subject: None,
                correlation_id: Some(corr(c)),
                causation_id: None,
                data: data.into(),
            };
            // Absichtlich nicht in Zeitreihenfolge eingefügt.
            for e in [
                ev(3, 1, "video.probed", "2026-01-01T00:00:02.000Z", "{}"),
                ev(
                    1,
                    1,
                    "video.ingested",
                    "2026-01-01T00:00:01.000Z",
                    r#"{"inbox_relpath":"Konzerte/alpha.mkv","path":"work/a/original.mkv"}"#,
                ),
                ev(
                    2,
                    2,
                    "video.ingested",
                    "2026-01-02T00:00:00.000Z",
                    r#"{"path":"work/b/original.mkv"}"#,
                ),
                ev(4, 1, "encode.completed", "2026-01-01T00:00:09.000Z", "{}"),
            ] {
                events::insert(conn, &e)?;
            }
            // Video 3 hat ein frisches Event und ist DUPLICATE (nie hängend).
            events::insert(conn, &ev(5, 3, "video.ingested", RECENT, "{}"))?;
            Ok(())
        })
        .await
        .unwrap();
    let cookie = login(&app.router).await;
    (app, cookie)
}

async fn list(app: &TestApp, c: &str, query: &str) -> Value {
    let api = OpenApi::load();
    let r = get(&app.router, &format!("/api/v1/videos?{query}"), Some(c)).await;
    check(&api, "listVideos", &r, StatusCode::OK)
}

async fn ids(app: &TestApp, c: &str, query: &str) -> Vec<i64> {
    list(app, c, query).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn list_pages_with_cursor() {
    let (app, c) = seeded().await;
    let p1 = list(&app, &c, "limit=2&sort=created_at&include_hidden=true").await;
    assert_eq!(p1["total"], 5);
    assert_eq!(p1["items"][0]["id"], 1);
    let cur = p1["next_cursor"].as_str().unwrap().to_owned();
    let p2 = list(
        &app,
        &c,
        &format!("limit=2&sort=created_at&include_hidden=true&cursor={cur}"),
    )
    .await;
    assert_eq!(p2["items"][0]["id"], 3);
    let cur = p2["next_cursor"].as_str().unwrap().to_owned();
    let p3 = list(
        &app,
        &c,
        &format!("limit=2&sort=created_at&include_hidden=true&cursor={cur}"),
    )
    .await;
    assert_eq!(p3["items"].as_array().unwrap().len(), 1);
    assert!(p3["next_cursor"].is_null());
    assert!(p3.as_object().unwrap().contains_key("next_cursor"));
}

#[tokio::test]
async fn list_hides_rejected_discarded_replaced_by_default() {
    let (app, c) = seeded().await;
    app.writer
        .call(|conn| {
            videos::set_status(
                conn,
                3,
                VideoStatus::Discarded,
                "2026-01-06T00:00:00.000Z",
                None,
            )
        })
        .await
        .unwrap();
    let sorted = |q: &'static str| {
        let (app, c) = (&app, &c);
        async move {
            let mut v = ids(app, c, q).await;
            v.sort_unstable();
            v
        }
    };
    assert_eq!(sorted("").await, [1, 2]);
    assert_eq!(sorted("include_hidden=false").await, [1, 2]);
    assert_eq!(sorted("include_hidden=true").await, [1, 2, 3, 4, 5]);
    assert_eq!(
        sorted("status=REJECTED").await,
        [4],
        "an explicit status wins"
    );
    assert_eq!(sorted("status=DISCARDED&status=REPLACED").await, [3, 5]);
    // Counter and pagination follow the filter.
    let p = list(&app, &c, "limit=1&sort=created_at").await;
    assert_eq!(p["total"], 2);
    assert_eq!(p["items"][0]["id"], 1);
    assert!(p["next_cursor"].is_string());
    let cur = p["next_cursor"].as_str().unwrap().to_owned();
    let p = list(&app, &c, &format!("limit=1&sort=created_at&cursor={cur}")).await;
    assert_eq!(p["items"][0]["id"], 2);
    assert!(p["next_cursor"].is_null());
    let p = list(&app, &c, "include_hidden=true&limit=1").await;
    assert_eq!(p["total"], 5);

    // The detail page and the timeline stay reachable for hidden videos.
    let api = OpenApi::load();
    for id in [3, 4, 5] {
        let r = get(&app.router, &format!("/api/v1/videos/{id}"), Some(&c)).await;
        check(&api, "getVideo", &r, StatusCode::OK);
        let r = get(
            &app.router,
            &format!("/api/v1/videos/{id}/events"),
            Some(&c),
        )
        .await;
        check(&api, "getVideoTimeline", &r, StatusCode::OK);
    }
}

#[tokio::test]
async fn invalid_params_are_400() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    for q in [
        "limit=0",
        "limit=501",
        "limit=x",
        "cursor=%21%21",
        "status=NOPE",
        "origin=other",
        "artist_id=x",
        "min_height=-1",
        "max_height=x",
        "min_duration_s=-1",
        "max_duration_s=x",
        "hdr=yes",
        "has_warnings=1",
        "include_hidden=1",
        "stalled=maybe",
        "created_from=yesterday",
        "created_to=2026-01-01",
        "sort=bogus",
        "sort=--created_at",
    ] {
        let r = get(&app.router, &format!("/api/v1/videos?{q}"), Some(&c)).await;
        check(&api, "listVideos", &r, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn unauthenticated_is_401() {
    let (app, _c) = seeded().await;
    let api = OpenApi::load();
    for (op, uri) in [
        ("listVideos", "/api/v1/videos"),
        ("getVideo", "/api/v1/videos/1"),
        ("getVideoTimeline", "/api/v1/videos/1/events"),
        ("getVideoThumbnail", "/api/v1/videos/1/thumbnail"),
    ] {
        let r = get(&app.router, uri, None).await;
        check(&api, op, &r, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn filter_q_and_status() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "q=GAMMA").await, [3]);
    assert_eq!(
        ids(&app, &c, "q=Alpha.mp4").await,
        [1],
        "matches stored_path"
    );
    assert_eq!(
        ids(&app, &c, "status=STORED&status=REJECTED&sort=created_at").await,
        [1, 4]
    );
    assert_eq!(ids(&app, &c, "status=ENCODING").await, [2]);
}

#[tokio::test]
async fn filter_origin_artist_codecs_profile_host() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "origin=download").await, [2]);
    assert_eq!(ids(&app, &c, "artist_id=1").await, [1]);
    assert!(ids(&app, &c, "artist_id=99").await.is_empty());
    assert_eq!(ids(&app, &c, "video_codec=av1").await, [1]);
    assert_eq!(ids(&app, &c, "src_video_codec=h264").await, [2]);
    assert_eq!(ids(&app, &c, "encode_profile=av1-slow").await, [1]);
    assert_eq!(ids(&app, &c, "encoded_on=macmini").await, [1]);
}

#[tokio::test]
async fn filter_height_duration() {
    let (app, c) = seeded().await;
    // Video 1: Ergebnis 1080p (COALESCE), Video 2: 720p.
    assert_eq!(ids(&app, &c, "min_height=1000").await, [1]);
    assert_eq!(ids(&app, &c, "max_height=720").await, [2]);
    assert_eq!(ids(&app, &c, "min_duration_s=60").await, [1]);
    assert_eq!(ids(&app, &c, "max_duration_s=60").await, [2]);
}

#[tokio::test]
async fn filter_hdr_warnings_dates() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "hdr=true").await, [1]);
    assert_eq!(
        ids(&app, &c, "hdr=false&sort=created_at&include_hidden=true").await,
        [2, 3, 4, 5]
    );
    assert_eq!(ids(&app, &c, "has_warnings=true").await, [1]);
    assert_eq!(
        ids(
            &app,
            &c,
            "has_warnings=false&sort=created_at&include_hidden=true"
        )
        .await,
        [2, 3, 4, 5]
    );
    assert_eq!(
        ids(
            &app,
            &c,
            "created_from=2026-01-02T00:00:00Z&created_to=2026-01-04T00:00:00Z&sort=created_at&include_hidden=true"
        )
        .await,
        [2, 3]
    );
    assert_eq!(
        ids(
            &app,
            &c,
            "created_from=2026-01-04T01:00:00%2B01:00&sort=created_at&include_hidden=true"
        )
        .await,
        [4, 5]
    );
}

fn catalog_cfg(v: Value) -> vp_common::generated::CatalogConfig {
    serde_json::from_value(serde_json::json!({ "stuck_jobs": v })).unwrap()
}

#[tokio::test]
async fn stalled_follows_policy_changes_without_restart() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "stalled=true").await, [2]);

    // Ignored state: video 2 (ENCODING) no longer counts, neither as filter nor as field.
    app.stuck_policy.apply_config(&catalog_cfg(
        serde_json::json!({"ignored_states": ["ENCODING"]}),
    ));
    assert!(ids(&app, &c, "stalled=true").await.is_empty());
    assert_eq!(
        ids(
            &app,
            &c,
            "stalled=false&sort=created_at&include_hidden=true"
        )
        .await,
        [1, 2, 3, 4, 5]
    );
    let v = check(
        &OpenApi::load(),
        "getVideo",
        &get(&app.router, "/api/v1/videos/2", Some(&c)).await,
        StatusCode::OK,
    );
    assert_eq!(v["stalled"], false);

    // Very long state timeout: not stalled yet.
    app.stuck_policy.apply_config(&catalog_cfg(
        serde_json::json!({"default_timeout_s": 60, "state_timeouts_s": {"ENCODING": 100_000_000}}),
    ));
    assert!(ids(&app, &c, "stalled=true").await.is_empty());

    // Short timeout again: stalled.
    app.stuck_policy.apply_config(&catalog_cfg(
        serde_json::json!({"default_timeout_s": 60, "state_timeouts_s": {"ENCODING": 60}}),
    ));
    assert_eq!(ids(&app, &c, "stalled=true").await, [2]);
}

#[tokio::test]
async fn filter_stalled() {
    let (app, c) = seeded().await;
    assert_eq!(ids(&app, &c, "stalled=true").await, [2]);
    assert_eq!(
        ids(
            &app,
            &c,
            "stalled=false&sort=created_at&include_hidden=true"
        )
        .await,
        [1, 3, 4, 5]
    );
    let all = list(&app, &c, "sort=created_at&include_hidden=true").await;
    let flags: Vec<bool> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["stalled"].as_bool().unwrap())
        .collect();
    assert_eq!(flags, [false, true, false, false, false]);
}

#[tokio::test]
async fn sort_values() {
    let (app, c) = seeded().await;
    assert_eq!(
        ids(&app, &c, "include_hidden=true").await,
        [5, 4, 3, 2, 1],
        "default -created_at"
    );
    assert_eq!(
        ids(&app, &c, "sort=created_at&include_hidden=true").await,
        [1, 2, 3, 4, 5]
    );
    assert_eq!(
        ids(&app, &c, "sort=-created_at&include_hidden=true").await,
        [5, 4, 3, 2, 1]
    );
    assert_eq!(
        ids(&app, &c, "sort=updated_at&include_hidden=true")
            .await
            .len(),
        5
    );
    assert_eq!(
        ids(&app, &c, "sort=-updated_at&include_hidden=true")
            .await
            .len(),
        5
    );
    assert_eq!(
        ids(&app, &c, "sort=original_name&include_hidden=true").await,
        [1, 2, 4, 5, 3]
    );
    assert_eq!(
        ids(&app, &c, "sort=-original_name&include_hidden=true").await,
        [3, 5, 4, 2, 1]
    );
    assert_eq!(
        ids(&app, &c, "sort=size_bytes&include_hidden=true").await[0],
        1,
        "only video 1 has a result size"
    );
    assert_eq!(
        ids(&app, &c, "sort=-size_bytes&include_hidden=true").await[0],
        1
    );
    assert_eq!(
        ids(&app, &c, "sort=duration_s&include_hidden=true").await[..2],
        [2, 1]
    );
    assert_eq!(
        ids(&app, &c, "sort=-duration_s&include_hidden=true").await[..2],
        [1, 2]
    );
}

#[tokio::test]
async fn summary_fields() {
    let (app, c) = seeded().await;
    let l = list(&app, &c, "sort=created_at").await;
    let v = &l["items"][0];
    assert_eq!(
        v["artist"],
        serde_json::json!({"id": 1, "name": "Lena Muster"})
    );
    assert_eq!(v["title"], "Alpha");
    assert_eq!(v["video_codec"], "av1");
    assert_eq!(v["height"], 1080);
    assert_eq!(v["size_bytes"], 1000);
    assert_eq!(v["src_size_bytes"], 5000);
    assert_eq!(v["stored_path"], "library/L/Lena - Alpha.mp4");
    let v2 = &l["items"][1];
    assert!(v2["artist"].is_null());
    assert_eq!(v2["video_codec"], "h264", "falls back to the source");
}

#[tokio::test]
async fn get_video_detail_fields() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/videos/1", Some(&c)).await;
    let v = check(&api, "getVideo", &r, StatusCode::OK);
    assert_eq!(v["inbox_relpath"], "Konzerte/alpha.mkv");
    assert_eq!(
        v["status_since"], "2026-01-01T00:00:09.000Z",
        "latest event"
    );
    assert_eq!(v["replaces"], 5);
    assert!(v["replaced_by"].is_null());
    assert_eq!(v["source"]["hdr"], "HDR10");
    assert_eq!(
        v["source"]["audio_codecs"],
        serde_json::json!(["aac", "opus"])
    );
    assert_eq!(v["source"]["duration_s"], 120.0);
    assert_eq!(v["source"]["audio_channels"], 6);
    assert_eq!(v["source"]["audio_bitrate"], 384_000);
    assert_eq!(v["source"]["video_bitrate"], 4_488_000);
    assert!(v["result"]["audio_channels"].is_null());
    assert_eq!(v["result"]["video_codec"], "av1");
    assert_eq!(
        v["encode"],
        serde_json::json!({"profile":"av1-slow","settings":{"crf":28},"encoded_on":"macmini","encode_seconds":42.5})
    );
    assert_eq!(v["sort"]["rule"], "parent_folder");
    assert_eq!(v["sort"]["artist"]["name"], "Lena Muster");
    assert!(v["sort"]["suggested_artist"].is_null());
    assert_eq!(v["warnings"][0]["code"], "SUBS");
    assert!(
        v["open_duplicate_id"].as_i64().is_some(),
        "duplicate refers to video 1 as existing"
    );
    assert!(v["open_reject_id"].is_null());
    assert_eq!(v["stalled"], false);

    let v2 = check(
        &api,
        "getVideo",
        &get(&app.router, "/api/v1/videos/2", Some(&c)).await,
        StatusCode::OK,
    );
    assert!(v2["result"].is_null());
    assert!(v2["encode"].is_null());
    assert!(v2["sort"].is_null());
    assert_eq!(v2["stalled"], true);
    assert_eq!(v2["source"]["audio_codecs"], serde_json::json!(["aac"]));

    let v4 = check(
        &api,
        "getVideo",
        &get(&app.router, "/api/v1/videos/4", Some(&c)).await,
        StatusCode::OK,
    );
    assert_eq!(v4["open_reject_id"], 1);
    let v5 = check(
        &api,
        "getVideo",
        &get(&app.router, "/api/v1/videos/5", Some(&c)).await,
        StatusCode::OK,
    );
    assert_eq!(v5["replaced_by"], 1);
}

#[tokio::test]
async fn get_unknown_or_invalid_video() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    for (op, uri) in [
        ("getVideo", "/api/v1/videos/99"),
        ("getVideoTimeline", "/api/v1/videos/99/events"),
        ("getVideoThumbnail", "/api/v1/videos/99/thumbnail"),
    ] {
        let r = get(&app.router, uri, Some(&c)).await;
        check(&api, op, &r, StatusCode::NOT_FOUND);
    }
    for (op, uri) in [
        ("getVideo", "/api/v1/videos/0"),
        ("getVideo", "/api/v1/videos/x"),
        ("getVideoTimeline", "/api/v1/videos/-1/events"),
        ("getVideoThumbnail", "/api/v1/videos/0/thumbnail"),
    ] {
        let r = get(&app.router, uri, Some(&c)).await;
        check(&api, op, &r, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn thumbnail_timeout_is_503_with_retry_after() {
    let root = media_root();
    let app = test_app_with_storage_extractor(root.path(), Arc::new(TimeoutExtractor));
    let (app, c) = seed(app).await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/videos/1/thumbnail", Some(&c)).await;
    assert_eq!(r.header("retry-after"), Some("30"));
    check(
        &api,
        "getVideoThumbnail",
        &r,
        StatusCode::SERVICE_UNAVAILABLE,
    );
}

#[tokio::test]
async fn timeline_ascending_only_own_events() {
    let (app, c) = seeded().await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/videos/1/events", Some(&c)).await;
    let p = check(&api, "getVideoTimeline", &r, StatusCode::OK);
    let types: Vec<&str> = p["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["video.ingested", "video.probed", "encode.completed"]
    );
    assert_eq!(p["total"], 3);
    let r = get(&app.router, "/api/v1/videos/1/events?limit=2", Some(&c)).await;
    let p = check(&api, "getVideoTimeline", &r, StatusCode::OK);
    assert!(p["next_cursor"].is_string());
    let r = get(&app.router, "/api/v1/videos/1/events?limit=0", Some(&c)).await;
    check(&api, "getVideoTimeline", &r, StatusCode::BAD_REQUEST);
}

fn media_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("library/L")).unwrap();
    std::fs::write(root.path().join("library/L/Lena - Alpha.mp4"), b"x").unwrap();
    std::fs::create_dir_all(root.path().join("work/b")).unwrap();
    std::fs::write(root.path().join("work/b/original.mkv"), b"x").unwrap();
    root
}

#[tokio::test]
async fn thumbnail_cached() {
    let root = media_root();
    let (app, c) = seeded_media(root.path()).await;
    let api = OpenApi::load();
    let _ = api;
    let r1 = get(&app.router, "/api/v1/videos/1/thumbnail?t=5", Some(&c)).await;
    assert_eq!(r1.status, StatusCode::OK);
    assert_eq!(r1.header("content-type"), Some("image/jpeg"));
    assert_eq!(r1.header("cache-control"), Some("private, max-age=86400"));
    assert_eq!(&r1.body[..2], &[0xFF, 0xD8]);
    let r2 = get(&app.router, "/api/v1/videos/1/thumbnail?t=5", Some(&c)).await;
    assert_eq!(r2.body, r1.body);
    assert_eq!(
        app.extractor
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    get(
        &app.router,
        "/api/v1/videos/1/thumbnail?t=5&width=640",
        Some(&c),
    )
    .await;
    assert_eq!(
        app.extractor
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
    // Video 2 ist noch nicht abgelegt: Quelle aus `video.ingested`.
    let r = get(&app.router, "/api/v1/videos/2/thumbnail", Some(&c)).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn thumbnail_bad_params_400() {
    let root = media_root();
    let (app, c) = seeded_media(root.path()).await;
    let api = OpenApi::load();
    for q in ["width=100", "width=x", "t=-1", "t=abc"] {
        let r = get(
            &app.router,
            &format!("/api/v1/videos/1/thumbnail?{q}"),
            Some(&c),
        )
        .await;
        check(&api, "getVideoThumbnail", &r, StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        app.extractor
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn thumbnail_missing_file_404() {
    let root = media_root();
    let (app, c) = seeded_media(root.path()).await;
    let api = OpenApi::load();
    // Video 4 hat weder Ablageort noch `video.ingested`.
    let r = get(&app.router, "/api/v1/videos/4/thumbnail", Some(&c)).await;
    check(&api, "getVideoThumbnail", &r, StatusCode::NOT_FOUND);
    // Ohne Medienwurzel ebenfalls 404.
    let (app, c) = seeded().await;
    let r = get(&app.router, "/api/v1/videos/1/thumbnail", Some(&c)).await;
    check(&api, "getVideoThumbnail", &r, StatusCode::NOT_FOUND);
    assert_eq!(
        app.extractor
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn thumbnail_path_escape_is_404() {
    let root = media_root();
    let (app, c) = seeded_media(root.path()).await;
    app.writer
        .call(|conn| {
            videos::set_stored(conn, 1, Some("../../etc/passwd"), None, "t")?;
            Ok(())
        })
        .await
        .unwrap();
    let r = get(&app.router, "/api/v1/videos/1/thumbnail", Some(&c)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        app.extractor
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

/// Library-style videos for the encode filters (1920x1080 @ 25 fps; 10_368_000 bit/s = 0.2 bpp).
async fn encode_seed() -> (TestApp, String) {
    let app = test_app();
    app.writer
        .call(|conn| {
            let specs = [
                // (status, encode status, codec, size, video bit rate)
                (
                    VideoStatus::Stored,
                    EncodeStatus::NotEncoded,
                    "h264",
                    2000,
                    Some(10_368_000),
                ),
                (
                    VideoStatus::Stored,
                    EncodeStatus::Done,
                    "av1",
                    1000,
                    Some(5_184_000),
                ),
                (
                    VideoStatus::Unorganized,
                    EncodeStatus::NotEncoded,
                    "HEVC",
                    3000,
                    None,
                ),
                (
                    VideoStatus::SortQueued,
                    EncodeStatus::NotEncoded,
                    "vp9",
                    4000,
                    Some(20_736_000),
                ),
            ];
            for (i, (status, enc, codec, size, bitrate)) in specs.into_iter().enumerate() {
                let n = i as u64 + 1;
                let id = videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr(n),
                        original_name: format!("e{n}.mkv"),
                        origin: "manual".into(),
                        origin_ref: None,
                        status,
                        sha256_original: format!("{n:064x}"),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                    },
                )?;
                let src = MediaInfo {
                    video_codec: Some(codec.into()),
                    size_bytes: Some(size),
                    width: Some(1920),
                    height: Some(1080),
                    fps: Some(25.0),
                    video_bitrate: bitrate,
                    ..Default::default()
                };
                videos::set_source_info(conn, id, &src, None, Some(60.0), "t")?;
                let detail = (enc == EncodeStatus::Done).then_some("ok");
                videos::set_encode_status(conn, id, enc, detail, "t", None)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let cookie = login(&app.router).await;
    (app, cookie)
}

async fn sorted_ids(app: &TestApp, c: &str, query: &str) -> Vec<i64> {
    let mut v = ids(app, c, query).await;
    v.sort_unstable();
    v
}

#[tokio::test]
async fn filter_encode_status_size_codec_and_bits_per_pixel() {
    let (app, c) = encode_seed().await;
    let q = |query: &'static str| sorted_ids(&app, &c, query);
    assert_eq!(q("encode_status=NONE").await, [1, 3, 4]);
    assert_eq!(q("encode_status=DONE").await, [2]);
    assert_eq!(
        q("encode_status=NONE&encode_status=DONE").await,
        [1, 2, 3, 4]
    );
    assert_eq!(q("encode_status=QUEUED").await, Vec::<i64>::new());
    // Size of the current file, inclusive.
    assert_eq!(q("min_size_bytes=2000").await, [1, 3, 4]);
    assert_eq!(q("max_size_bytes=2000").await, [1, 2]);
    assert_eq!(q("min_size_bytes=2000&max_size_bytes=3000").await, [1, 3]);
    // Codec, case-insensitive; excluding keeps unknown codecs.
    assert_eq!(q("codec=hevc").await, [3]);
    assert_eq!(q("codec=H264&codec=av1").await, [1, 2]);
    assert_eq!(q("exclude_codec=AV1&exclude_codec=hevc").await, [1, 4]);
    assert_eq!(q("exclude_codec=").await, [1, 2, 3, 4]);
    // Bits per pixel, inclusive; unknown never matches.
    assert_eq!(q("min_bits_per_pixel=0.2").await, [1, 4]);
    assert_eq!(q("max_bits_per_pixel=0.2").await, [1, 2]);
    assert_eq!(q("min_bits_per_pixel=0").await, [1, 2, 4]);
    // Combined.
    assert_eq!(
        q("encode_status=NONE&exclude_codec=av1&min_bits_per_pixel=0.2&min_size_bytes=2000").await,
        [1, 4]
    );
}

#[tokio::test]
async fn summary_and_detail_carry_encode_fields() {
    let (app, c) = encode_seed().await;
    let l = list(&app, &c, "sort=created_at").await;
    let by_id = |id: i64| {
        l["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap()
            .clone()
    };
    let v1 = by_id(1);
    assert_eq!(v1["encode_status"], "NONE");
    assert!(v1["encode_detail"].is_null());
    assert!((v1["bits_per_pixel"].as_f64().unwrap() - 0.2).abs() < 1e-12);
    let v2 = by_id(2);
    assert_eq!(
        (v2["encode_status"].as_str(), v2["encode_detail"].as_str()),
        (Some("DONE"), Some("ok"))
    );
    assert!(by_id(3)["bits_per_pixel"].is_null());
    let r = get(&app.router, "/api/v1/videos/2", Some(&c)).await;
    let d = check(&OpenApi::load(), "getVideo", &r, StatusCode::OK);
    assert_eq!(
        (d["encode_status"].as_str(), d["encode_detail"].as_str()),
        (Some("DONE"), Some("ok"))
    );
}

#[tokio::test]
async fn invalid_encode_filters_are_400() {
    let (app, c) = encode_seed().await;
    let api = OpenApi::load();
    for q in [
        "encode_status=nope",
        "min_size_bytes=-1",
        "max_size_bytes=x",
        "codec=a-b",
        "exclude_codec=h%2064",
        "min_bits_per_pixel=-0.1",
        "max_bits_per_pixel=NaN",
        "max_bits_per_pixel=inf",
    ] {
        let r = get(&app.router, &format!("/api/v1/videos?{q}"), Some(&c)).await;
        check(&api, "listVideos", &r, StatusCode::BAD_REQUEST);
    }
}

/// Same-millisecond events from different services: the endpoint lists each one after its
/// causation parent, even when the child's ULID sorts first (E2E `test_unique_video_is_stored`).
#[tokio::test]
async fn timeline_orders_same_millisecond_events_causally() {
    let (app, c) = seeded().await;
    let time = "2026-01-01T00:00:09.000Z";
    app.writer
        .call(move |conn| {
            for (n, ty, parent) in [
                (90, "video.unique", Some(99)),
                (91, "sort.requested", Some(90)),
                (99, "match.completed", None),
            ] {
                events::insert(
                    conn,
                    &EventRecord {
                        id: eid(n),
                        r#type: ty.into(),
                        version: 1,
                        source: "analyzer@nas-01".into(),
                        time: time.into(),
                        subject: None,
                        correlation_id: Some(corr(1)),
                        causation_id: parent.map(eid),
                        data: "{}".into(),
                    },
                )?;
            }
            Ok::<_, vp_catalog::db::DbError>(())
        })
        .await
        .unwrap();
    let api = OpenApi::load();
    let mut types = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let q = cursor.map_or(String::new(), |c| format!("&cursor={c}"));
        let r = get(
            &app.router,
            &format!("/api/v1/videos/1/events?limit=2{q}"),
            Some(&c),
        )
        .await;
        let p = check(&api, "getVideoTimeline", &r, StatusCode::OK);
        for e in p["items"].as_array().unwrap() {
            types.push(e["type"].as_str().unwrap().to_owned());
        }
        match p["next_cursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    let pos = |ty: &str| types.iter().position(|t| t == ty).unwrap();
    assert!(pos("match.completed") < pos("video.unique"), "{types:?}");
    assert!(pos("video.unique") < pos("sort.requested"), "{types:?}");
    assert_eq!(types.len(), 6, "{types:?}");
}
