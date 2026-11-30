//! A projected `encode.completed`/`encode.failed` removes the encode from the live view (#218).

mod support;

use axum::http::StatusCode;
use support::*;
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};
use vp_catalog::projection::consumer::finish_live_encode;
use vp_common::generated::{EncodeProgressV1, Envelope};

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

fn example(ty: &str) -> Envelope {
    let p = format!(
        "{}/../../schemas/examples/{ty}.v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

async fn active(app: &TestApp, cookie: &str) -> usize {
    let r = get(&app.router, "/api/v1/dashboard", Some(cookie)).await;
    let b = check(&OpenApi::load(), "getDashboard", &r, StatusCode::OK);
    b["active_encodes"].as_array().unwrap().len()
}

async fn record(app: &TestApp) {
    let p: EncodeProgressV1 =
        serde_json::from_value(example("encode.progress").data.into()).unwrap();
    app.progress
        .record(&p, "encoder@nas", std::time::SystemTime::now())
        .await;
}

async fn run(ty: &str) {
    let app = test_app();
    let cookie = login(&app.router).await;
    app.writer
        .call(|conn| {
            videos::insert(
                conn,
                &NewVideo {
                    correlation_id: VID.into(),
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
        .unwrap();
    record(&app).await;
    assert_eq!(active(&app, &cookie).await, 1);

    // An unrelated event type leaves the entry alone.
    finish_live_encode(&app.progress, &example("encode.progress"));
    assert_eq!(active(&app, &cookie).await, 1);

    let env = example(ty);
    finish_live_encode(&app.progress, &env);
    assert_eq!(active(&app, &cookie).await, 0);
    // Redelivery (duplicate) is harmless.
    finish_live_encode(&app.progress, &env);
    assert_eq!(active(&app, &cookie).await, 0);
}

#[tokio::test]
async fn completed_removes_active_encode() {
    run("encode.completed").await;
}

#[tokio::test]
async fn failed_removes_active_encode() {
    run("encode.failed").await;
}
