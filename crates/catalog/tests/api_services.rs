mod support;

use axum::http::StatusCode;
use support::*;
use ulid::Ulid;
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};
use vp_common::generated::{
    EncodeProgressV1, Percent, ServiceHeartbeatV1, ServiceHeartbeatV1Capabilities,
    ServiceHeartbeatV1Load, ServiceHeartbeatV1Status, ServiceName, VideoId,
};

fn hb(status: ServiceHeartbeatV1Status) -> ServiceHeartbeatV1 {
    ServiceHeartbeatV1 {
        capabilities: Some(ServiceHeartbeatV1Capabilities {
            platform: Some("linux/amd64".into()),
            hwaccel: vec!["qsv".into()],
            encode_profiles: vec!["av1-archive".try_into().unwrap()],
            parallel_jobs: std::num::NonZeroU64::new(2),
            ..Default::default()
        }),
        commit: Some("0123456789ab".try_into().unwrap()),
        host: "nas".try_into().unwrap(),
        instance: "encoder-nas".try_into().unwrap(),
        interval_s: Some(10.0),
        load: Some(ServiceHeartbeatV1Load {
            active_jobs: Some(1),
            cpu_percent: Some(12.5),
            memory_bytes: Some(4096),
        }),
        service: ServiceName::Encoder,
        started_at: Some(chrono::Utc::now()),
        status,
        status_detail: Some("SMB weg".into()),
        version: "0.1.0".try_into().unwrap(),
    }
}

fn now(_: &TestApp) -> std::time::SystemTime {
    std::time::SystemTime::now()
}

#[tokio::test]
async fn list_services_empty_and_filled() {
    let app = test_app();
    let c = login(&app.router).await;
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/services", Some(&c)).await;
    let b = check(&api, "listServices", &r, StatusCode::OK);
    assert_eq!(b["items"], serde_json::json!([]));

    app.services.record(
        "encoder@nas",
        hb(ServiceHeartbeatV1Status::Paused),
        now(&app),
    );
    app.services.record(
        "analyzer@nas",
        hb(ServiceHeartbeatV1Status::Degraded),
        now(&app),
    );
    let mut cat = hb(ServiceHeartbeatV1Status::Running);
    cat.service = ServiceName::Catalog;
    cat.commit = None;
    app.services.record("catalog@nas", cat, now(&app));
    let r = get(&app.router, "/api/v1/services", Some(&c)).await;
    let b = check(&api, "listServices", &r, StatusCode::OK);
    let items = b["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["pausable"], true);
    assert_eq!(items[1]["instance"], "catalog@nas");
    assert_eq!(items[1]["pausable"], false);
    assert_eq!(items[0]["commit"], "0123456789ab");
    assert!(items[1].get("commit").is_none(), "no commit in heartbeat");
    let items = &items[..1]
        .iter()
        .chain(items[2..].iter())
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(items[0]["instance"], "analyzer@nas");
    assert_eq!(items[0]["status"], "degraded");
    assert_eq!(items[1]["paused"], true);
    assert_eq!(items[1]["status"], "online");
    assert_eq!(items[1]["load"]["max_jobs"], 2);
    assert_eq!(items[1]["load"]["mem_bytes"], 4096);
}

#[tokio::test]
async fn list_services_requires_login() {
    let app = test_app();
    let r = get(&app.router, "/api/v1/services", None).await;
    let b = check(
        &OpenApi::load(),
        "listServices",
        &r,
        StatusCode::UNAUTHORIZED,
    );
    assert_eq!(b["status"], 401);
}

#[tokio::test]
async fn get_service_ok_offline_400_401_404() {
    let app = test_app();
    let c = login(&app.router).await;
    let api = OpenApi::load();
    app.services.record(
        "encoder@nas",
        hb(ServiceHeartbeatV1Status::Running),
        now(&app),
    );
    // Die Test-Uhr steht auf „jetzt“; ein Heartbeat aus der Vergangenheit ist offline.
    app.services.record(
        "sorter@nas",
        hb(ServiceHeartbeatV1Status::Running),
        std::time::SystemTime::now() - std::time::Duration::from_secs(3600),
    );

    let r = get(&app.router, "/api/v1/services/encoder@nas", Some(&c)).await;
    let b = check(&api, "getService", &r, StatusCode::OK);
    assert_eq!(b["status"], "online");
    let r = get(&app.router, "/api/v1/services/encoder%40nas", Some(&c)).await;
    check(&api, "getService", &r, StatusCode::OK);
    let r = get(&app.router, "/api/v1/services/sorter@nas", Some(&c)).await;
    let b = check(&api, "getService", &r, StatusCode::OK);
    assert_eq!(b["status"], "offline");

    let r = get(&app.router, "/api/v1/services/Bad_Name@nas", Some(&c)).await;
    check(&api, "getService", &r, StatusCode::BAD_REQUEST);
    let r = get(&app.router, "/api/v1/services/nohost", Some(&c)).await;
    check(&api, "getService", &r, StatusCode::BAD_REQUEST);
    let r = get(&app.router, "/api/v1/services/encoder@nope", Some(&c)).await;
    check(&api, "getService", &r, StatusCode::NOT_FOUND);
    let r = get(&app.router, "/api/v1/services/encoder@nas", None).await;
    check(&api, "getService", &r, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn dashboard_shows_running_encode() {
    let app = test_app();
    let c = login(&app.router).await;
    let ulid = Ulid::from_parts(1_700_000_000_000, 3);
    let corr = ulid.to_string();
    app.writer
        .call(move |conn| {
            videos::insert(
                conn,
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
        .unwrap();
    app.progress
        .record(
            &EncodeProgressV1 {
                attempt: std::num::NonZeroU64::new(1),
                encoded_s: None,
                eta_s: Some(30.0),
                fps: Some(25.0),
                percent: Percent(42.0),
                profile: "av1-archive".try_into().unwrap(),
                speed: Some(1.5),
                video_id: VideoId(ulid.to_string().parse().unwrap()),
            },
            "encoder@nas",
            std::time::SystemTime::now(),
        )
        .await;
    let r = get(&app.router, "/api/v1/dashboard", Some(&c)).await;
    let b = check(&OpenApi::load(), "getDashboard", &r, StatusCode::OK);
    let a = b["active_encodes"].as_array().unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0]["original_name"], "x.mkv");
    assert_eq!(a[0]["percent"], 42.0);
    assert_eq!(a[0]["instance"], "encoder@nas");
}
