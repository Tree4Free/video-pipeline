//! `GET /encode/preview`: the encode rules applied to the library (issue #331). The KV bucket is
//! replaced by the in-memory store; every response is checked against the OpenAPI document.

mod support;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use support::*;
use vp_catalog::db::videos::{self, EncodeStatus, MediaInfo, NewVideo, VideoStatus};

const MIB: i64 = 1024 * 1024;
const T: &str = "2026-01-01T00:00:00.000Z";

struct Fx {
    app: TestApp,
    cookie: String,
    api: OpenApi,
}

async fn fx_with(app: TestApp) -> Fx {
    let cookie = login(&app.router).await;
    let f = Fx {
        app,
        cookie,
        api: OpenApi::load(),
    };
    f.seed().await;
    f
}

impl Fx {
    /// 1920x1080 @ 25 fps; 10_368_000 bit/s = 0.2 bits per pixel.
    async fn seed(&self) {
        self.app
            .writer
            .call(|conn| {
                let specs = [
                    // 1: hit with the defaults
                    (
                        VideoStatus::Stored,
                        EncodeStatus::NotEncoded,
                        "h264",
                        2048 * MIB,
                        Some(10_368_000),
                    ),
                    // 2: exactly the minimum size, upper-case codec
                    (
                        VideoStatus::Unorganized,
                        EncodeStatus::NotEncoded,
                        "HEVC",
                        1024 * MIB,
                        Some(10_368_000),
                    ),
                    // 3: one byte too small
                    (
                        VideoStatus::Stored,
                        EncodeStatus::NotEncoded,
                        "h264",
                        1024 * MIB - 1,
                        Some(10_368_000),
                    ),
                    // 4: skipped codec
                    (
                        VideoStatus::Stored,
                        EncodeStatus::NotEncoded,
                        "av1",
                        2048 * MIB,
                        Some(10_368_000),
                    ),
                    // 5: bits per pixel unknown
                    (
                        VideoStatus::Stored,
                        EncodeStatus::NotEncoded,
                        "h264",
                        2048 * MIB,
                        None,
                    ),
                    // 6: already encoded
                    (
                        VideoStatus::Stored,
                        EncodeStatus::Done,
                        "h264",
                        2048 * MIB,
                        Some(10_368_000),
                    ),
                    // 7: not in the library yet
                    (
                        VideoStatus::SortQueued,
                        EncodeStatus::NotEncoded,
                        "h264",
                        2048 * MIB,
                        Some(10_368_000),
                    ),
                ];
                for (i, (status, enc, codec, size, bitrate)) in specs.into_iter().enumerate() {
                    let n = i + 1;
                    let id = videos::insert(
                        conn,
                        &NewVideo {
                            correlation_id: ulid::Ulid::from_parts(1_700_000_000_000 + n as u64, 0)
                                .to_string(),
                            original_name: format!("p{n}.mkv"),
                            origin: "manual".into(),
                            origin_ref: None,
                            status,
                            sha256_original: format!("sha-p{n}"),
                            created_at: T.into(),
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
                    videos::set_source_info(conn, id, &src, None, Some(60.0), T)?;
                    videos::set_encode_status(conn, id, enc, None, T, None)?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn preview(&self, query: &str) -> Resp {
        get(
            &self.app.router,
            &format!("/api/v1/encode/preview{query}"),
            Some(&self.cookie),
        )
        .await
    }

    async fn ok(&self, query: &str) -> Value {
        check(
            &self.api,
            "previewEncodeRules",
            &self.preview(query).await,
            StatusCode::OK,
        )
    }

    async fn store_analyzer(&self, value: Value) {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req = axum::http::Request::builder()
            .method(Method::PUT)
            .uri("/api/v1/settings/analyzer")
            .header("cookie", &self.cookie)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                json!({ "value": value }).to_string(),
            ))
            .unwrap();
        let resp = self.app.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    }
}

async fn fx() -> Fx {
    fx_with(test_app()).await
}

#[tokio::test]
async fn defaults_without_stored_configuration() {
    let f = fx_with(test_app_without_config_store()).await;
    let b = f.ok("").await;
    assert_eq!(b["source"], "stored");
    assert_eq!(b["count"], 2, "videos 1 and 2");
    assert_eq!(b["total_size_bytes"], 3072 * MIB);
    assert_eq!(b["policy"]["mode"], "rules");
    assert_eq!(b["policy"]["min_size_mb"], 1024);
    assert_eq!(b["policy"]["skip_codecs"], json!(["av1"]));
    assert_eq!(
        b["filter"],
        json!({
            "encode_status": ["NONE"], "min_size_bytes": 1024 * MIB,
            "exclude_codec": ["av1"], "min_bits_per_pixel": 0.05
        })
    );
}

#[tokio::test]
async fn stored_configuration_is_used() {
    let f = fx().await;
    f.store_analyzer(json!({ "encode_policy": { "min_size_mb": 0, "skip_codecs": [] } }))
        .await;
    let b = f.ok("").await;
    assert_eq!(b["source"], "stored");
    assert_eq!(
        b["count"], 4,
        "videos 1 to 4; unknown bits per pixel never match"
    );
    assert_eq!(
        b["policy"]["min_bits_per_pixel"], 0.05,
        "unset fields keep the default"
    );
    assert_eq!(
        b["filter"],
        json!({"encode_status": ["NONE"], "min_bits_per_pixel": 0.05})
    );
}

#[tokio::test]
async fn draft_overrides_single_fields_and_is_not_saved() {
    let f = fx().await;
    f.store_analyzer(json!({ "encode_policy": { "min_size_mb": 2048 } }))
        .await;
    assert_eq!(
        f.ok("").await["count"],
        1,
        "stored: only the 2 GiB h264 file"
    );
    let b = f.ok("?min_size_mb=1024").await;
    assert_eq!(
        (b["source"].as_str(), b["count"].as_i64()),
        (Some("draft"), Some(2))
    );
    assert_eq!(b["policy"]["min_size_mb"], 1024);
    // The draft keeps the other stored fields; skip_codecs= is the empty list.
    assert_eq!(f.ok("?min_size_mb=1024&skip_codecs=").await["count"], 3);
    assert_eq!(
        f.ok("?skip_codecs=h264&skip_codecs=hevc").await["count"],
        1,
        "only av1"
    );
    // Threshold 0 lets unknown bits per pixel match.
    let b = f.ok("?min_bits_per_pixel=0&min_size_mb=1024").await;
    assert_eq!(b["count"], 3, "videos 1, 2 and 5");
    assert!(b["filter"].get("min_bits_per_pixel").is_none());
    // Back to the stored values.
    assert_eq!(f.ok("").await["count"], 1);
}

#[tokio::test]
async fn mode_off_matches_nothing() {
    let f = fx().await;
    let b = f.ok("?mode=off").await;
    assert_eq!(
        (b["count"].as_i64(), b["total_size_bytes"].as_i64()),
        (Some(0), Some(0))
    );
    assert!(b["filter"].is_null());
    assert_eq!(b["policy"]["mode"], "off");
    f.store_analyzer(json!({ "encode_policy": { "mode": "off" } }))
        .await;
    let b = f.ok("").await;
    assert_eq!(
        (b["count"].as_i64(), b["source"].as_str()),
        (Some(0), Some("stored"))
    );
    assert!(b["filter"].is_null());
}

#[tokio::test]
async fn filter_lists_the_same_videos_through_the_video_list() {
    let f = fx().await;
    for query in [
        "",
        "?min_size_mb=0&skip_codecs=",
        "?min_bits_per_pixel=0",
        "?min_size_mb=2048",
    ] {
        let b = f.ok(query).await;
        let filter = b["filter"].as_object().unwrap();
        let mut qs = Vec::new();
        for (k, v) in filter {
            match v {
                Value::Array(items) => {
                    qs.extend(items.iter().map(|i| format!("{k}={}", i.as_str().unwrap())))
                }
                other => qs.push(format!("{k}={other}")),
            }
        }
        let r = get(
            &f.app.router,
            &format!(
                "/api/v1/videos?{}&status=STORED&status=UNORGANIZED&limit=200",
                qs.join("&")
            ),
            Some(&f.cookie),
        )
        .await;
        let list = check(&f.api, "listVideos", &r, StatusCode::OK);
        assert_eq!(list["total"], b["count"], "{query}");
    }
}

#[tokio::test]
async fn invalid_parameters() {
    let f = fx().await;
    for q in [
        "?min_size_mb=x",
        "?min_size_mb=-1",
        "?min_bits_per_pixel=NaN",
        "?min_bits_per_pixel=y",
    ] {
        check(
            &f.api,
            "previewEncodeRules",
            &f.preview(q).await,
            StatusCode::BAD_REQUEST,
        );
    }
    // Schema violations of the draft are 422.
    for q in [
        "?mode=sometimes",
        "?min_bits_per_pixel=-1",
        "?skip_codecs=AV1",
        "?skip_codecs=av1&skip_codecs=av1",
    ] {
        check(
            &f.api,
            "previewEncodeRules",
            &f.preview(q).await,
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    }
}

#[tokio::test]
async fn requires_login() {
    let f = fx().await;
    let r = get(&f.app.router, "/api/v1/encode/preview", None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}
