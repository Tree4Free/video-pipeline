mod support;

use axum::http::StatusCode;
use serde_json::Value;
use support::*;
use ulid::Ulid;
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::rejects::{self, NewReject, RejectResolution};
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};

fn new_reject(
    code: &str,
    service: &str,
    video_id: Option<i64>,
    event_id: Option<String>,
) -> NewReject {
    NewReject {
        video_id,
        file_path: format!("rejected/{code}.mkv"),
        reason_code: code.into(),
        reason_detail: Some("detail".into()),
        service: service.into(),
        event_id,
        created_at: "2026-01-01T00:00:00.000Z".into(),
    }
}

/// r1 (offen, mit Video), r2 (offen, Name aus Event), r3 (RETRIED), r4 (DELETED, ohne Namen).
async fn seeded() -> (TestApp, String, Vec<i64>) {
    let app = test_app();
    let ids = app
        .writer
        .call(|conn| {
            let vid = videos::insert(
                conn,
                &NewVideo {
                    correlation_id: Ulid::from_parts(1, 0).to_string(),
                    original_name: "video.mkv".into(),
                    origin: "manual".into(),
                    origin_ref: None,
                    status: VideoStatus::Rejected,
                    sha256_original: "sha".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )?;
            let ev = Ulid::from_parts(1_700_000_000_000, 0).to_string();
            events::insert(
                conn,
                &EventRecord {
                    id: ev.clone(),
                    r#type: "video.rejected".into(),
                    version: 1,
                    source: "analyzer@h".into(),
                    time: "2026-01-01T00:00:00.000Z".into(),
                    subject: None,
                    correlation_id: None,
                    causation_id: None,
                    data: r#"{"original_name":"from-event.avi"}"#.into(),
                },
            )?;
            let r1 = rejects::insert(
                conn,
                &new_reject("ENCODE_FAILED", "encoder", Some(vid), None),
            )?;
            let r2 = rejects::insert(
                conn,
                &new_reject("PROBE_FAILED", "analyzer", None, Some(ev)),
            )?;
            let r3 = rejects::insert(conn, &new_reject("TOO_SHORT", "analyzer", None, None))?;
            let r4 = rejects::insert(conn, &new_reject("MANUAL", "analyzer", None, None))?;
            rejects::set_resolved(conn, r3, RejectResolution::Retried)?;
            rejects::set_resolved(conn, r4, RejectResolution::Deleted)?;
            Ok(vec![r1, r2, r3, r4])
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
    let r = get(&app.router, &format!("/api/v1/rejects{q}"), Some(c)).await;
    check(&OpenApi::load(), "listRejects", &r, status)
}

#[tokio::test]
async fn list_paging() {
    let (app, c, i) = seeded().await;
    let b = list(&app, &c, "?resolved=any&limit=3", StatusCode::OK).await;
    assert_eq!(ids(&b), [i[3], i[2], i[1]]);
    assert_eq!(b["total"], 4);
    let cur = b["next_cursor"].as_str().unwrap();
    let b = list(
        &app,
        &c,
        &format!("?resolved=any&limit=3&cursor={cur}"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(ids(&b), [i[0]]);
    assert!(b["next_cursor"].is_null());
    list(&app, &c, "?limit=0", StatusCode::BAD_REQUEST).await;
    list(&app, &c, "?cursor=%21", StatusCode::BAD_REQUEST).await;
}

#[tokio::test]
async fn filter_reason_codes() {
    let (app, c, i) = seeded().await;
    let b = list(
        &app,
        &c,
        "?resolved=any&reason_code=ENCODE_FAILED&reason_code=MANUAL",
        StatusCode::OK,
    )
    .await;
    assert_eq!(ids(&b), [i[3], i[0]]);
    list(&app, &c, "?reason_code=NOPE", StatusCode::BAD_REQUEST).await;
}

#[tokio::test]
async fn filter_service() {
    let (app, c, i) = seeded().await;
    let b = list(&app, &c, "?resolved=any&service=encoder", StatusCode::OK).await;
    assert_eq!(ids(&b), [i[0]]);
}

#[tokio::test]
async fn filter_resolved_variants() {
    let (app, c, i) = seeded().await;
    assert_eq!(ids(&list(&app, &c, "", StatusCode::OK).await), [i[1], i[0]]);
    assert_eq!(
        ids(&list(&app, &c, "?resolved=open", StatusCode::OK).await),
        [i[1], i[0]]
    );
    assert_eq!(
        ids(&list(&app, &c, "?resolved=RETRIED", StatusCode::OK).await),
        [i[2]]
    );
    assert_eq!(
        ids(&list(&app, &c, "?resolved=DELETED", StatusCode::OK).await),
        [i[3]]
    );
    assert_eq!(
        list(&app, &c, "?resolved=any", StatusCode::OK).await["total"],
        4
    );
    list(&app, &c, "?resolved=x", StatusCode::BAD_REQUEST).await;
}

#[tokio::test]
async fn original_name_from_video_or_event() {
    let (app, c, i) = seeded().await;
    let b = list(&app, &c, "?resolved=any", StatusCode::OK).await;
    let name = |id: i64| {
        b["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap()["original_name"]
            .clone()
    };
    assert_eq!(name(i[0]), "video.mkv");
    assert_eq!(name(i[1]), "from-event.avi");
    assert!(name(i[3]).is_null());
}

#[tokio::test]
async fn detail_unknown_and_auth() {
    let (app, c, i) = seeded().await;
    let api = OpenApi::load();
    let r = get(&app.router, &format!("/api/v1/rejects/{}", i[1]), Some(&c)).await;
    let b = check(&api, "getReject", &r, StatusCode::OK);
    assert_eq!(b["original_name"], "from-event.avi");
    assert_eq!(b["reason_detail"], "detail");
    let r = get(&app.router, "/api/v1/rejects/999", Some(&c)).await;
    check(&api, "getReject", &r, StatusCode::NOT_FOUND);
    let r = get(&app.router, "/api/v1/rejects/abc", Some(&c)).await;
    check(&api, "getReject", &r, StatusCode::BAD_REQUEST);
    let r = get(&app.router, "/api/v1/rejects", None).await;
    check(&api, "listRejects", &r, StatusCode::UNAUTHORIZED);
    let r = get(&app.router, "/api/v1/rejects/1", None).await;
    check(&api, "getReject", &r, StatusCode::UNAUTHORIZED);
}
