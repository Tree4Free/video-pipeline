//! Command-Endpunkte (Issue #14): je Endpunkt genau ein schema-valides Command, Fehlerfälle,
//! Idempotenz. NATS wird durch den Mock-Publisher aus `support` ersetzt.

mod support;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use support::*;
use ulid::Ulid;
use vp_catalog::db::artists::{self, NewArtist};
use vp_catalog::db::duplicates::{self, NewDuplicate};
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::rejects::{self, NewReject};
use vp_catalog::db::sort_info::{self, SortInfo};
use vp_catalog::db::trash::{self, NewTrashEntry};
use vp_catalog::db::videos::{self, EncodeStatus, MediaInfo, NewVideo, VideoStatus};

const T: &str = "2026-01-01T00:00:00.000Z";

fn ulid(n: u64) -> String {
    Ulid::from_parts(1_700_000_000_000 + n, 0).to_string()
}

struct Fx {
    app: TestApp,
    cookie: String,
    api: OpenApi,
}

async fn fx() -> Fx {
    let app = test_app();
    let cookie = login(&app.router).await;
    Fx {
        app,
        cookie,
        api: OpenApi::load(),
    }
}

impl Fx {
    async fn post(&self, uri: &str, body: Option<Value>) -> Resp {
        send(
            &self.app.router,
            Method::POST,
            uri,
            Some(&self.cookie),
            body,
        )
        .await
    }

    async fn post_key(&self, uri: &str, key: &str, body: Option<Value>) -> Resp {
        let mut b = axum::http::Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header("cookie", &self.cookie)
            .header("idempotency-key", key);
        let req = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                b.body(axum::body::Body::from(v.to_string()))
            }
            None => b.body(axum::body::Body::empty()),
        }
        .unwrap();
        use tower::ServiceExt;
        let resp = self.app.router.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        use http_body_util::BodyExt;
        Resp {
            status: parts.status,
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes().to_vec(),
        }
    }

    async fn video(&self, n: u64, status: VideoStatus) -> i64 {
        let corr = ulid(n);
        self.app
            .writer
            .call(move |conn| {
                videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr,
                        original_name: format!("v{n}.mkv"),
                        origin: "manual".into(),
                        origin_ref: None,
                        status,
                        sha256_original: format!("sha-{n}"),
                        created_at: T.into(),
                    },
                )
            })
            .await
            .unwrap()
    }

    async fn artist(&self, name: &str) -> i64 {
        let name = name.to_owned();
        self.app
            .writer
            .call(move |conn| {
                artists::insert(
                    conn,
                    &NewArtist {
                        match_key: name.to_lowercase(),
                        name,
                        source: "manual".into(),
                        created_at: T.into(),
                    },
                )
            })
            .await
            .unwrap()
    }

    async fn trash_entry(&self, path: &str, ulid: Option<String>) -> i64 {
        let path = path.to_owned();
        self.app
            .writer
            .call(move |conn| {
                let id = trash::insert(
                    conn,
                    &NewTrashEntry {
                        video_id: None,
                        path,
                        kind: "original".into(),
                        size_bytes: 10,
                        added_at: T.into(),
                    },
                )?;
                if let Some(u) = ulid {
                    trash::set_ulid(conn, id, &u)?;
                }
                Ok(id)
            })
            .await
            .unwrap()
    }

    /// Genau ein Command wurde veröffentlicht; liefert Subject und Umschlag (schema-validiert).
    fn one_command(&self) -> (String, Value) {
        let sent = self.app.publisher.commands();
        assert_eq!(sent.len(), 1, "expected exactly one command: {sent:#?}");
        let (subject, _, env) = &sent[0];
        assert_valid_command(subject, env);
        let v = serde_json::to_value(env).unwrap();
        assert_eq!(v["data"]["requested_by"], USER);
        (subject.clone(), v)
    }

    fn none_sent(&self) {
        assert!(self.app.publisher.commands().is_empty());
    }
}

fn accepted(f: &Fx, op: &str, r: &Resp) -> Value {
    let body = check(&f.api, op, r, StatusCode::ACCEPTED);
    let sent = f.app.publisher.commands();
    let env = &sent.last().expect("command").2;
    assert_eq!(body["command_id"], env.id.as_str());
    body
}

// ───────────────────────────── Services ─────────────────────────────

#[tokio::test]
async fn pause_and_resume_publish_one_valid_command() {
    let f = fx().await;
    let r = f
        .post(
            "/api/v1/services/encoder@macmini/pause",
            Some(json!({"reason": "Wartung"})),
        )
        .await;
    let body = accepted(&f, "pauseService", &r);
    assert_eq!(body["subject"], "vp.service.pause");
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.service.pause");
    assert_eq!(env["data"]["service"], "encoder");
    assert_eq!(env["data"]["instance"], "encoder@macmini");
    assert_eq!(env["data"]["reason"], "Wartung");
    assert_eq!(env["source"], "catalog@testhost");

    let r = f
        .post("/api/v1/services/encoder@macmini/resume", None)
        .await;
    accepted(&f, "resumeService", &r);
    assert_eq!(f.app.publisher.commands().len(), 2);
}

#[tokio::test]
async fn pause_and_resume_non_pausable_service_409() {
    let f = fx().await;
    for (op, id) in [("pause", "pauseService"), ("resume", "resumeService")] {
        let r = f
            .post(&format!("/api/v1/services/catalog@testhost/{op}"), None)
            .await;
        check(&f.api, id, &r, StatusCode::CONFLICT);
    }
    f.none_sent();
}

#[tokio::test]
async fn pause_invalid_instance_404() {
    let f = fx().await;
    for inst in ["encoder", "nope@host", "@host", "encoder@"] {
        let r = f
            .post(&format!("/api/v1/services/{inst}/pause"), None)
            .await;
        check(&f.api, "pauseService", &r, StatusCode::NOT_FOUND);
    }
    f.none_sent();
}

// ───────────────────────────── Jobs ─────────────────────────────

#[tokio::test]
async fn retry_publishes_one_valid_command() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::HashQueued).await;
    let r = f
        .post(
            &format!("/api/v1/videos/{id}/jobs/retry"),
            Some(json!({"reason": "hängt"})),
        )
        .await;
    let body = accepted(&f, "retryVideoJob", &r);
    assert_eq!(body["correlation_id"], ulid(1));
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.job.retry");
    assert_eq!(env["data"]["stage"], "hash");
    assert_eq!(env["data"]["reason"], "hängt");
    assert!(env["data"].get("profile").is_none());
    assert_eq!(env["data"]["video_id"], ulid(1));
    assert_eq!(env["correlation_id"], ulid(1));
}

#[tokio::test]
async fn retry_encode_passes_profile_and_reason() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::EncodeQueued).await;
    let r = f
        .post(
            &format!("/api/v1/videos/{id}/jobs/retry"),
            Some(json!({"profile": "av1-svt-essential", "reason": "Qualität"})),
        )
        .await;
    accepted(&f, "retryVideoJob", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.job.retry");
    assert_eq!(env["data"]["stage"], "encode");
    assert_eq!(env["data"]["profile"], "av1-svt-essential");
    assert_eq!(env["data"]["reason"], "Qualität");
}

async fn record_progress_for(f: &Fx, corr: &str) {
    let p = format!(
        "{}/../../schemas/examples/encode.progress.v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let env: vp_common::generated::Envelope =
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let mut data = serde_json::to_value(&env.data).unwrap();
    data["video_id"] = json!(corr);
    let msg: vp_common::generated::EncodeProgressV1 = serde_json::from_value(data).unwrap();
    f.app
        .progress
        .record(&msg, "encoder@nas", std::time::SystemTime::now())
        .await;
}

#[tokio::test]
async fn retry_of_encoding_video_without_events_or_progress_is_orphaned() {
    let f = fx().await;
    // `updated_at` is far in the past and no encoder reports progress.
    let id = f.video(1, VideoStatus::Encoding).await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
        .await;
    accepted(&f, "retryVideoJob", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["stage"], "encode");
    assert_eq!(env["data"]["orphaned"], true);
}

#[tokio::test]
async fn retry_of_encoding_video_with_live_progress_is_not_orphaned() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Encoding).await;
    record_progress_for(&f, &ulid(1)).await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
        .await;
    accepted(&f, "retryVideoJob", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["orphaned"], false);
}

#[tokio::test]
async fn retry_of_other_states_is_never_orphaned() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::EncodeQueued).await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
        .await;
    accepted(&f, "retryVideoJob", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["orphaned"], false);
}

#[tokio::test]
async fn retry_invalid_options_are_400() {
    let f = fx().await;
    let enc = f.video(1, VideoStatus::EncodeQueued).await;
    let hash = f.video(2, VideoStatus::HashQueued).await;
    for (id, body) in [
        (enc, json!({"profile": "Not Valid"})),
        (enc, json!({"reason": "x".repeat(501)})),
        (hash, json!({"profile": "av1-svt-essential"})),
    ] {
        let r = f
            .post(&format!("/api/v1/videos/{id}/jobs/retry"), Some(body))
            .await;
        check(&f.api, "retryVideoJob", &r, StatusCode::BAD_REQUEST);
    }
    f.none_sent();
}

#[tokio::test]
async fn retry_rejected_video_uses_reject_service() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Rejected).await;
    f.app
        .writer
        .call(move |conn| {
            rejects::insert(
                conn,
                &NewReject {
                    video_id: Some(id),
                    file_path: "rejected/x".into(),
                    reason_code: "ENCODE_FAILED".into(),
                    reason_detail: None,
                    service: "encoder".into(),
                    event_id: None,
                    created_at: T.into(),
                },
            )
        })
        .await
        .unwrap();
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
        .await;
    accepted(&f, "retryVideoJob", &r);
    assert_eq!(f.one_command().1["data"]["stage"], "encode");
}

#[tokio::test]
async fn retry_unknown_video_404() {
    let f = fx().await;
    let r = f.post("/api/v1/videos/999/jobs/retry", None).await;
    check(&f.api, "retryVideoJob", &r, StatusCode::NOT_FOUND);
    let r = f.post("/api/v1/videos/abc/jobs/retry", None).await;
    check(&f.api, "retryVideoJob", &r, StatusCode::NOT_FOUND);
    f.none_sent();
}

#[tokio::test]
async fn retry_final_state_409() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Stored).await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
        .await;
    check(&f.api, "retryVideoJob", &r, StatusCode::CONFLICT);
    f.none_sent();
}

#[tokio::test]
async fn retry_unknown_body_field_is_400_problem() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Probed).await;
    let r = f
        .post(
            &format!("/api/v1/videos/{id}/jobs/retry"),
            Some(json!({"x": 1})),
        )
        .await;
    check(&f.api, "retryVideoJob", &r, StatusCode::BAD_REQUEST);
    f.none_sent();
}

#[tokio::test]
async fn cancel_publishes_one_valid_command() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Encoding).await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/cancel"), None)
        .await;
    accepted(&f, "cancelVideoJob", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.job.cancel");
    assert_eq!(env["data"]["stage"], "encode");
}

#[tokio::test]
async fn cancel_wrong_state_409() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Probed).await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/cancel"), None)
        .await;
    check(&f.api, "cancelVideoJob", &r, StatusCode::CONFLICT);
    let r = f.post("/api/v1/videos/999/jobs/cancel", None).await;
    check(&f.api, "cancelVideoJob", &r, StatusCode::NOT_FOUND);
    f.none_sent();
}

// ───────────────────────────── Duplikate ─────────────────────────────

async fn duplicate(f: &Fx) -> i64 {
    let new = f.video(1, VideoStatus::Duplicate).await;
    let old = f.video(2, VideoStatus::Stored).await;
    f.app
        .writer
        .call(move |conn| {
            duplicates::insert(
                conn,
                &NewDuplicate {
                    video_id: new,
                    existing_id: old,
                    match_type: "perceptual".into(),
                    query_match_pct: Some(90.0),
                    target_match_pct: Some(90.0),
                    new_is_better: Some(true),
                    comparison: None,
                    thresholds: None,
                },
            )
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn resolve_publishes_one_valid_command() {
    let f = fx().await;
    let d = duplicate(&f).await;
    let r = f
        .post(
            &format!("/api/v1/duplicates/{d}/resolve"),
            Some(json!({"action": "replace"})),
        )
        .await;
    accepted(&f, "resolveDuplicate", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.duplicate.resolve");
    assert_eq!(env["data"]["action"], "replace");
    assert_eq!(env["data"]["video_id"], ulid(1));
    assert_eq!(env["data"]["existing_video_id"], ulid(2));
}

#[tokio::test]
async fn resolve_errors_400_404_409() {
    let f = fx().await;
    let d = duplicate(&f).await;
    let uri = format!("/api/v1/duplicates/{d}/resolve");
    let r = f.post(&uri, Some(json!({"action": "explode"}))).await;
    check(&f.api, "resolveDuplicate", &r, StatusCode::BAD_REQUEST);
    let r = f.post(&uri, None).await;
    check(&f.api, "resolveDuplicate", &r, StatusCode::BAD_REQUEST);
    let r = f
        .post(
            "/api/v1/duplicates/999/resolve",
            Some(json!({"action": "defer"})),
        )
        .await;
    check(&f.api, "resolveDuplicate", &r, StatusCode::NOT_FOUND);
    f.none_sent();
}

#[tokio::test]
async fn resolve_closed_409() {
    let f = fx().await;
    let d = duplicate(&f).await;
    f.app
        .writer
        .call(move |conn| {
            duplicates::resolve(conn, d, duplicates::DuplicateStatus::Discarded, "x", T).map(|_| ())
        })
        .await
        .unwrap();
    let r = f
        .post(
            &format!("/api/v1/duplicates/{d}/resolve"),
            Some(json!({"action": "discard"})),
        )
        .await;
    check(&f.api, "resolveDuplicate", &r, StatusCode::CONFLICT);
    f.none_sent();
}

// ───────────────────────────── Rejects ─────────────────────────────

async fn reject(f: &Fx, with_video: bool, service: &str) -> i64 {
    let video = if with_video {
        Some(f.video(1, VideoStatus::Rejected).await)
    } else {
        None
    };
    let service = service.to_owned();
    f.app
        .writer
        .call(move |conn| {
            rejects::insert(
                conn,
                &NewReject {
                    video_id: video,
                    file_path: "rejected/x".into(),
                    reason_code: "PROBE_FAILED".into(),
                    reason_detail: None,
                    service,
                    event_id: None,
                    created_at: T.into(),
                },
            )
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn reject_retry_publishes_one_valid_command() {
    let f = fx().await;
    let id = reject(&f, true, "hash-worker").await;
    let r = f.post(&format!("/api/v1/rejects/{id}/retry"), None).await;
    accepted(&f, "retryReject", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.job.retry");
    assert_eq!(env["data"]["stage"], "hash");
}

#[tokio::test]
async fn reject_retry_errors() {
    let f = fx().await;
    let r = f.post("/api/v1/rejects/999/retry", None).await;
    check(&f.api, "retryReject", &r, StatusCode::NOT_FOUND);
    let no_video = reject(&f, false, "analyzer").await;
    let r = f
        .post(&format!("/api/v1/rejects/{no_video}/retry"), None)
        .await;
    check(&f.api, "retryReject", &r, StatusCode::CONFLICT);
    let done = reject(&f, true, "analyzer").await;
    f.app
        .writer
        .call(move |conn| rejects::set_resolved(conn, done, rejects::RejectResolution::Retried))
        .await
        .unwrap();
    let r = f.post(&format!("/api/v1/rejects/{done}/retry"), None).await;
    check(&f.api, "retryReject", &r, StatusCode::CONFLICT);
    f.none_sent();
}

#[tokio::test]
async fn reject_trash_publishes_one_valid_command() {
    let f = fx().await;
    let id = reject(&f, true, "analyzer").await;
    let r = f.post(&format!("/api/v1/rejects/{id}/trash"), None).await;
    accepted(&f, "trashReject", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.reject.trash");
    assert_eq!(env["data"]["path"], "rejected/x");
}

#[tokio::test]
async fn reject_trash_errors() {
    let f = fx().await;
    let r = f.post("/api/v1/rejects/999/trash", None).await;
    check(&f.api, "trashReject", &r, StatusCode::NOT_FOUND);
    let r = f.post("/api/v1/rejects/abc/trash", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let no_video = reject(&f, false, "analyzer").await;
    let r = f
        .post(&format!("/api/v1/rejects/{no_video}/trash"), None)
        .await;
    check(&f.api, "trashReject", &r, StatusCode::CONFLICT);
    let done = reject(&f, true, "analyzer").await;
    f.app
        .writer
        .call(move |conn| rejects::set_resolved(conn, done, rejects::RejectResolution::Deleted))
        .await
        .unwrap();
    let r = f.post(&format!("/api/v1/rejects/{done}/trash"), None).await;
    check(&f.api, "trashReject", &r, StatusCode::CONFLICT);
    f.none_sent();
}

#[tokio::test]
async fn reject_trash_invalid_idempotency_key_400() {
    let f = fx().await;
    let id = reject(&f, true, "analyzer").await;
    let r = f
        .post_key(&format!("/api/v1/rejects/{id}/trash"), "", None)
        .await;
    check(&f.api, "trashReject", &r, StatusCode::BAD_REQUEST);
    f.none_sent();
}

#[tokio::test]
async fn reject_trash_publish_failure_503() {
    let f = fx().await;
    let id = reject(&f, true, "analyzer").await;
    f.app
        .publisher
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let r = f.post(&format!("/api/v1/rejects/{id}/trash"), None).await;
    check(&f.api, "trashReject", &r, StatusCode::SERVICE_UNAVAILABLE);
}

// ───────────────────────────── Sortierung ─────────────────────────────

#[tokio::test]
async fn assign_publishes_one_valid_command() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Unorganized).await;
    let a = f.artist("Alice").await;
    let r = f
        .post(
            &format!("/api/v1/unsorted/{id}/assign"),
            Some(json!({"artist_id": a, "title": "Sommer"})),
        )
        .await;
    accepted(&f, "assignUnsorted", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.sort.assign");
    assert_eq!(env["data"]["artist"], "Alice");
    assert_eq!(env["data"]["title"], "Sommer");

    let r = f
        .post(
            &format!("/api/v1/unsorted/{id}/assign"),
            Some(json!({"artist_name": "Neu", "title": "T"})),
        )
        .await;
    accepted(&f, "assignUnsorted", &r);
    assert_eq!(f.app.publisher.commands().len(), 2);
}

#[tokio::test]
async fn assign_without_artist_publishes_command_without_artist() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Unorganized).await;
    let r = f
        .post(
            &format!("/api/v1/unsorted/{id}/assign"),
            Some(json!({"no_artist": true, "title": "Sommer"})),
        )
        .await;
    accepted(&f, "assignUnsorted", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.sort.assign");
    assert!(env["data"].get("artist").is_none(), "{env}");
    assert_eq!(env["data"]["title"], "Sommer");
}

#[tokio::test]
async fn assign_without_artist_rejects_artist_too() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Unorganized).await;
    let a = f.artist("Alice").await;
    let uri = format!("/api/v1/unsorted/{id}/assign");
    for body in [
        json!({"no_artist": true, "artist_id": a, "title": "T"}),
        json!({"no_artist": true, "artist_name": "x", "title": "T"}),
        json!({"no_artist": false, "title": "T"}),
    ] {
        let r = f.post(&uri, Some(body)).await;
        check(&f.api, "assignUnsorted", &r, StatusCode::BAD_REQUEST);
    }
    f.none_sent();
}

#[tokio::test]
async fn assign_errors() {
    let f = fx().await;
    let stored = f.video(1, VideoStatus::Stored).await;
    let a = f.artist("Alice").await;
    let uri = format!("/api/v1/unsorted/{stored}/assign");
    let r = f
        .post(&uri, Some(json!({"artist_id": a, "title": "T"})))
        .await;
    check(&f.api, "assignUnsorted", &r, StatusCode::CONFLICT);

    let un = f.video(2, VideoStatus::Unorganized).await;
    let uri = format!("/api/v1/unsorted/{un}/assign");
    let r = f.post(&uri, Some(json!({"title": "T"}))).await;
    check(&f.api, "assignUnsorted", &r, StatusCode::BAD_REQUEST);
    let r = f
        .post(
            &uri,
            Some(json!({"artist_id": a, "artist_name": "x", "title": "T"})),
        )
        .await;
    check(&f.api, "assignUnsorted", &r, StatusCode::BAD_REQUEST);
    let r = f
        .post(&uri, Some(json!({"artist_id": 999, "title": "T"})))
        .await;
    check(&f.api, "assignUnsorted", &r, StatusCode::NOT_FOUND);
    let r = f
        .post(
            "/api/v1/unsorted/999/assign",
            Some(json!({"artist_id": a, "title": "T"})),
        )
        .await;
    check(&f.api, "assignUnsorted", &r, StatusCode::NOT_FOUND);
    f.none_sent();
}

async fn suggest(f: &Fx, n: u64, artist: Option<i64>, title: &str) -> i64 {
    let id = f.video(n, VideoStatus::Unorganized).await;
    let title = title.to_owned();
    f.app
        .writer
        .call(move |conn| {
            sort_info::upsert(
                conn,
                &SortInfo {
                    video_id: id,
                    artist_id: None,
                    title,
                    rule: "unorganized".into(),
                    suggested_artist_id: artist,
                },
            )
        })
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn confirm_publishes_one_command_per_video() {
    let f = fx().await;
    let a = f.artist("Alice").await;
    let v1 = suggest(&f, 1, Some(a), "Eins").await;
    let v2 = suggest(&f, 2, Some(a), "Zwei").await;
    let v3 = suggest(&f, 3, None, "Drei").await;

    let r = f
        .post(
            "/api/v1/unsorted/suggestions/confirm",
            Some(json!({"video_ids": [v1, v3, 999]})),
        )
        .await;
    let body = check(&f.api, "confirmSortSuggestions", &r, StatusCode::ACCEPTED);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["video_id"], ulid(1));
    assert_eq!(env["data"]["artist"], "Alice");
    assert_eq!(env["data"]["title"], "Eins");

    // Alle Vorschläge eines Künstlers.
    let r = f
        .post(
            "/api/v1/unsorted/suggestions/confirm",
            Some(json!({"artist_id": a})),
        )
        .await;
    let body = check(&f.api, "confirmSortSuggestions", &r, StatusCode::ACCEPTED);
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(f.app.publisher.commands().len(), 3);
    let _ = (v2, v3);
}

#[tokio::test]
async fn confirm_needs_exactly_one_selector() {
    let f = fx().await;
    for b in [
        json!({}),
        json!({"video_ids": []}),
        json!({"video_ids": [1], "artist_id": 1}),
    ] {
        let r = f
            .post("/api/v1/unsorted/suggestions/confirm", Some(b))
            .await;
        check(
            &f.api,
            "confirmSortSuggestions",
            &r,
            StatusCode::BAD_REQUEST,
        );
    }
    let r = f
        .post(
            "/api/v1/unsorted/suggestions/confirm",
            Some(json!({"artist_id": 999})),
        )
        .await;
    assert_problem(&r, StatusCode::NOT_FOUND);
    f.none_sent();
}

// ───────────────────────────── Künstler ─────────────────────────────

fn event(id: String, ty: &str, time: &str) -> EventRecord {
    EventRecord {
        id,
        r#type: ty.into(),
        version: 1,
        source: "sorter@nas".into(),
        time: time.into(),
        subject: None,
        correlation_id: None,
        causation_id: None,
        data: "{}".into(),
    }
}

#[tokio::test]
async fn prerun_publishes_one_valid_command() {
    let f = fx().await;
    let r = f.post("/api/v1/artists/prerun", None).await;
    accepted(&f, "startArtistPrerun", &r);
    let (subject, _) = f.one_command();
    assert_eq!(subject, "vp.artist.prerun");
}

#[tokio::test]
async fn prerun_running_409() {
    let f = fx().await;
    f.app
        .writer
        .call(|conn| {
            events::insert(
                conn,
                &event(ulid(1), "artist.prerun", "2026-01-01T00:00:01.000Z"),
            )
        })
        .await
        .unwrap();
    let r = f.post("/api/v1/artists/prerun", None).await;
    check(&f.api, "startArtistPrerun", &r, StatusCode::CONFLICT);
    f.none_sent();

    // Nach dem Abschluss ist wieder ein Vorlauf möglich.
    f.app
        .writer
        .call(|conn| {
            events::insert(
                conn,
                &event(
                    ulid(2),
                    "artist.prerun_completed",
                    "2026-01-01T00:00:02.000Z",
                ),
            )
        })
        .await
        .unwrap();
    let r = f.post("/api/v1/artists/prerun", None).await;
    accepted(&f, "startArtistPrerun", &r);
}

#[tokio::test]
async fn import_publishes_command_for_new_artists_and_alias_events_for_existing() {
    let f = fx().await;
    let a = f.artist("Alice").await;
    let r = f
        .post(
            "/api/v1/artists/import",
            Some(json!({"artists": [
                {"name": "Bob"},
                {"name": "Ally", "alias_of": a},
                {"name": "Al", "alias_of": a},
            ]})),
        )
        .await;
    let body = check(&f.api, "importArtists", &r, StatusCode::ACCEPTED);
    let sent = f.app.publisher.commands();
    assert_eq!(sent.len(), 3, "{sent:#?}");
    // The response names the command, not an alias event.
    assert_eq!(body["command_id"], sent[0].2.id.as_str());
    for (subject, _, env) in &sent {
        if subject == "vp.artist.import" {
            assert_valid_command(subject, env);
        } else {
            assert_valid_event(env);
        }
    }
    assert_eq!(sent[0].0, "vp.artist.import");
    let cmd = serde_json::to_value(&sent[0].2).unwrap();
    // Aliases of an existing artist are not part of the command (the sorter must not send them).
    assert_eq!(cmd["data"]["artists"], json!([{"name": "Bob"}]));
    let aliases: Vec<_> = sent[1..]
        .iter()
        .map(|(s, _, e)| {
            let v = serde_json::to_value(e).unwrap();
            (
                s.clone(),
                v["data"]["artist_name"].clone(),
                v["data"]["alias"].clone(),
            )
        })
        .collect();
    assert_eq!(
        aliases,
        [
            (
                "vp.artist.alias_added".to_owned(),
                json!("Alice"),
                json!("Ally")
            ),
            (
                "vp.artist.alias_added".to_owned(),
                json!("Alice"),
                json!("Al")
            ),
        ]
    );
}

#[tokio::test]
async fn import_with_only_aliases_publishes_alias_events_and_accepts() {
    let f = fx().await;
    let a = f.artist("Alice").await;
    let r = f
        .post(
            "/api/v1/artists/import",
            Some(json!({"artists": [{"name": "Ally", "alias_of": a}]})),
        )
        .await;
    let body = check(&f.api, "importArtists", &r, StatusCode::ACCEPTED);
    let sent = f.app.publisher.commands();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "vp.artist.alias_added");
    assert_eq!(body["command_id"], sent[0].2.id.as_str());
    // Same request again: the alias exists now, nothing is left to import.
    let again = f
        .post(
            "/api/v1/artists/import",
            Some(json!({"artists": [{"name": "Ally", "alias_of": a}]})),
        )
        .await;
    check(&f.api, "importArtists", &again, StatusCode::CONFLICT);
    assert_eq!(f.app.publisher.commands().len(), 1);
}

#[tokio::test]
async fn import_alias_colliding_with_other_artist_409() {
    let f = fx().await;
    let a = f.artist("Alice").await;
    f.artist("Bob").await;
    let r = f
        .post(
            "/api/v1/artists/import",
            Some(json!({"artists": [{"name": "New"}, {"name": "bob", "alias_of": a}]})),
        )
        .await;
    check(&f.api, "importArtists", &r, StatusCode::CONFLICT);
    f.none_sent();
}

#[tokio::test]
async fn import_errors_400() {
    let f = fx().await;
    for b in [
        json!({"artists": []}),
        json!({"artists": [{"name": ""}]}),
        json!({"artists": [{"name": "x", "alias_of": 999}]}),
        json!({"artists": [{"name": "x", "extra": 1}]}),
        json!({}),
    ] {
        let r = f.post("/api/v1/artists/import", Some(b)).await;
        check(&f.api, "importArtists", &r, StatusCode::BAD_REQUEST);
    }
    f.none_sent();
}

// ───────────────────────────── Papierkorb ─────────────────────────────

#[tokio::test]
async fn trash_restore_publishes_one_valid_command() {
    let f = fx().await;
    let u = ulid(7);
    let id = f.trash_entry("trash/a", Some(u.clone())).await;
    let r = f.post(&format!("/api/v1/trash/{id}/restore"), None).await;
    accepted(&f, "restoreTrash", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.trash.restore");
    assert_eq!(env["data"]["trash_id"], u);
}

#[tokio::test]
async fn trash_restore_errors() {
    let f = fx().await;
    let r = f.post("/api/v1/trash/999/restore", None).await;
    check(&f.api, "restoreTrash", &r, StatusCode::NOT_FOUND);
    let id = f.trash_entry("trash/a", None).await;
    let r = f.post(&format!("/api/v1/trash/{id}/restore"), None).await;
    check(&f.api, "restoreTrash", &r, StatusCode::CONFLICT); // trash_restore_without_ulid_409
    let done = f.trash_entry("trash/b", Some(ulid(8))).await;
    f.app
        .writer
        .call(move |conn| trash::mark_purged(conn, done, T))
        .await
        .unwrap();
    let r = f.post(&format!("/api/v1/trash/{done}/restore"), None).await;
    check(&f.api, "restoreTrash", &r, StatusCode::CONFLICT);
    f.none_sent();
}

#[tokio::test]
async fn trash_purge_entry_publishes_one_valid_command() {
    let f = fx().await;
    let u = ulid(7);
    let id = f.trash_entry("trash/a", Some(u.clone())).await;
    let uri = format!("/api/v1/trash/{id}/purge");
    let r = f.post(&uri, Some(json!({"confirm": false}))).await;
    check(&f.api, "purgeTrashEntry", &r, StatusCode::BAD_REQUEST);
    let r = f.post(&uri, None).await;
    check(&f.api, "purgeTrashEntry", &r, StatusCode::BAD_REQUEST);
    f.none_sent();
    let r = f.post(&uri, Some(json!({"confirm": true}))).await;
    accepted(&f, "purgeTrashEntry", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.trash.purge");
    assert_eq!(env["data"]["trash_ids"], json!([u]));
    assert!(env["data"].get("all").is_none());
}

#[tokio::test]
async fn trash_purge_all_publishes_one_valid_command() {
    let f = fx().await;
    f.trash_entry("trash/a", Some(ulid(1))).await;
    f.trash_entry("trash/b", Some(ulid(2))).await;
    let r = f
        .post(
            "/api/v1/trash/purge",
            Some(json!({"confirm": true, "expected_count": 2})),
        )
        .await;
    accepted(&f, "purgeTrashAll", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["all"], true);
    assert!(env["data"].get("trash_ids").is_none());
}

#[tokio::test]
async fn purge_all_count_mismatch_409() {
    let f = fx().await;
    f.trash_entry("trash/a", Some(ulid(1))).await;
    let r = f
        .post(
            "/api/v1/trash/purge",
            Some(json!({"confirm": true, "expected_count": 5})),
        )
        .await;
    check(&f.api, "purgeTrashAll", &r, StatusCode::CONFLICT);
    let r = f
        .post(
            "/api/v1/trash/purge",
            Some(json!({"confirm": false, "expected_count": 1})),
        )
        .await;
    check(&f.api, "purgeTrashAll", &r, StatusCode::BAD_REQUEST);
    let r = f
        .post("/api/v1/trash/purge", Some(json!({"confirm": true})))
        .await;
    check(&f.api, "purgeTrashAll", &r, StatusCode::BAD_REQUEST);
    f.none_sent();
}

// ───────────────────────────── Infrastruktur ─────────────────────────────

#[tokio::test]
async fn commands_require_login_401() {
    let f = fx().await;
    for uri in [
        "/api/v1/trash/purge",
        "/api/v1/artists/prerun",
        "/api/v1/rejects/1/trash",
        "/api/v1/services/encoder@macmini/pause",
    ] {
        let r = send(&f.app.router, Method::POST, uri, None, None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
    }
    f.none_sent();
}

#[tokio::test]
async fn idempotency_key_returns_same_response_without_second_command() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Probed).await;
    let uri = format!("/api/v1/videos/{id}/jobs/retry");
    let first = f.post_key(&uri, "key-1", None).await;
    let first_body = accepted(&f, "retryVideoJob", &first);
    let second = f.post_key(&uri, "key-1", None).await;
    let second_body = check(&f.api, "retryVideoJob", &second, StatusCode::ACCEPTED);
    assert_eq!(first_body, second_body);
    assert_eq!(f.app.publisher.commands().len(), 1);
    // Anderer Schlüssel → neues Command.
    f.post_key(&uri, "key-2", None).await;
    assert_eq!(f.app.publisher.commands().len(), 2);
    // Gleicher Schlüssel an anderem Endpunkt → kein Treffer.
    let other = f.post_key("/api/v1/artists/prerun", "key-1", None).await;
    assert_eq!(other.status, StatusCode::ACCEPTED);
    assert_eq!(f.app.publisher.commands().len(), 3);
}

#[tokio::test]
async fn invalid_idempotency_key_400() {
    let f = fx().await;
    let d = duplicate(&f).await;
    let uri = format!("/api/v1/duplicates/{d}/resolve");
    for key in [String::new(), "x".repeat(65)] {
        let r = f
            .post_key(&uri, &key, Some(json!({"action": "defer"})))
            .await;
        check(&f.api, "resolveDuplicate", &r, StatusCode::BAD_REQUEST);
    }
    f.none_sent();
}

#[tokio::test]
async fn failed_request_is_not_cached() {
    let f = fx().await;
    let uri = "/api/v1/videos/999/jobs/retry";
    let r = f.post_key(uri, "k", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let id = f.video(1, VideoStatus::Probed).await;
    // Gleicher Schlüssel, aber anderer Pfad/Scope → ohnehin neu; Fehler wurde nicht gemerkt.
    let ok = f
        .post_key(&format!("/api/v1/videos/{id}/jobs/retry"), "k", None)
        .await;
    assert_eq!(ok.status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn publish_failure_503() {
    let f = fx().await;
    f.app
        .publisher
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let r = f.post("/api/v1/artists/prerun", None).await;
    check(
        &f.api,
        "startArtistPrerun",
        &r,
        StatusCode::SERVICE_UNAVAILABLE,
    );
    // Ein gescheitertes Veröffentlichen wird nicht per Idempotency-Key festgeschrieben.
    f.app
        .publisher
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let r = f.post_key("/api/v1/artists/prerun", "k", None).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
}

// ───────────────────────────── Optionales Encoding ─────────────────────────────

impl Fx {
    /// Video with a source (`codec`, `size`, bit rate at 1920x1080 @ 25 fps) and encode status.
    async fn lib_video(
        &self,
        n: u64,
        status: VideoStatus,
        enc: EncodeStatus,
        codec: &str,
        size: i64,
        bitrate: Option<i64>,
    ) -> i64 {
        let id = self.video(n, status).await;
        let src = MediaInfo {
            video_codec: Some(codec.into()),
            size_bytes: Some(size),
            width: Some(1920),
            height: Some(1080),
            fps: Some(25.0),
            video_bitrate: bitrate,
            ..Default::default()
        };
        self.app
            .writer
            .call(move |conn| {
                videos::set_source_info(conn, id, &src, None, Some(60.0), T)?;
                videos::set_encode_status(conn, id, enc, None, T, None)?;
                Ok(())
            })
            .await
            .unwrap();
        id
    }

    async fn plain(&self, n: u64, status: VideoStatus, enc: EncodeStatus) -> i64 {
        self.lib_video(n, status, enc, "h264", 1000, Some(10_368_000))
            .await
    }

    /// Commands sent so far as `(subject, data)`, every envelope validated against its schema.
    fn sent(&self) -> Vec<(String, Value)> {
        self.app
            .publisher
            .commands()
            .into_iter()
            .map(|(subject, _, env)| {
                assert_valid_command(&subject, &env);
                let v = serde_json::to_value(&env).unwrap();
                assert_eq!(v["data"]["requested_by"], USER);
                (subject, v["data"].clone())
            })
            .collect()
    }

    async fn select(&self, body: Value) -> Resp {
        self.post("/api/v1/videos/encode", Some(body)).await
    }
}

fn skipped(body: &Value) -> Vec<(i64, String)> {
    body["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["video_id"].as_i64().unwrap(),
                s["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn select_queue_by_ids_sends_one_command_per_eligible_video() {
    let f = fx().await;
    let v1 = f
        .plain(1, VideoStatus::Stored, EncodeStatus::NotEncoded)
        .await;
    let v2 = f.plain(2, VideoStatus::Stored, EncodeStatus::Done).await;
    let v3 = f.plain(3, VideoStatus::Stored, EncodeStatus::Queued).await;
    let v4 = f
        .plain(4, VideoStatus::Probed, EncodeStatus::NotEncoded)
        .await;
    let v5 = f
        .plain(5, VideoStatus::Unorganized, EncodeStatus::Failed)
        .await;
    let r = f
        .select(json!({
            "action": "queue", "profile": "av1-svt-essential",
            "video_ids": [v1, v2, v3, v4, v5, v1, 999]
        }))
        .await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert_eq!(
        body["items"].as_array().unwrap().len(),
        2,
        "duplicates are dropped"
    );
    assert_eq!(
        skipped(&body),
        [
            (v2, "reencode_not_confirmed".into()),
            (v3, "already_active".into()),
            (v4, "not_in_library".into()),
            (999, "not_found".into()),
        ]
    );
    let sent = f.sent();
    assert_eq!(sent.len(), 2);
    for ((subject, data), corr) in sent.iter().zip([ulid(1), ulid(5)]) {
        assert_eq!(subject, "vp.encode.select");
        assert_eq!(data["action"], "queue");
        assert_eq!(data["profile"], "av1-svt-essential");
        assert_eq!(data["video_id"], corr);
    }
    // The commands answer with their own IDs.
    let ids: Vec<_> = f
        .app
        .publisher
        .commands()
        .iter()
        .map(|(_, _, e)| e.id.to_string())
        .collect();
    let got: Vec<_> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["command_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(got, ids);
}

#[tokio::test]
async fn select_reencode_needs_confirmation() {
    let f = fx().await;
    let v = f.plain(1, VideoStatus::Stored, EncodeStatus::Done).await;
    let r = f.select(json!({"action": "queue", "video_ids": [v]})).await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert!(body["items"].as_array().unwrap().is_empty());
    assert_eq!(skipped(&body), [(v, "reencode_not_confirmed".into())]);
    f.none_sent();
    let r = f
        .select(json!({"action": "queue", "video_ids": [v], "confirm_reencode": true}))
        .await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["action"], "queue");
    assert!(env["data"].get("profile").is_none());
}

#[tokio::test]
async fn select_exclude_and_include() {
    let f = fx().await;
    let v1 = f
        .plain(1, VideoStatus::Stored, EncodeStatus::NotEncoded)
        .await;
    let v2 = f
        .plain(2, VideoStatus::Unorganized, EncodeStatus::Queued)
        .await;
    let v3 = f
        .plain(3, VideoStatus::Stored, EncodeStatus::Excluded)
        .await;
    let r = f
        .select(json!({"action": "exclude", "video_ids": [v1, v2, v3]}))
        .await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(skipped(&body), [(v3, "already_excluded".into())]);
    assert!(f.sent().iter().all(|(_, d)| d["action"] == "exclude"));

    let r = f
        .select(json!({"action": "include", "video_ids": [v1, v3]}))
        .await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert_eq!(skipped(&body), [(v1, "not_excluded".into())]);
    let sent = f.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].1["action"], "include");
    assert_eq!(sent[2].1["video_id"], ulid(3));
}

#[tokio::test]
async fn select_by_filter_uses_the_list_filters_on_library_videos() {
    let f = fx().await;
    // Matches: library, not encoded, not av1, >= 2000 bytes, >= 0.2 bits per pixel.
    let hit1 = f
        .lib_video(
            1,
            VideoStatus::Stored,
            EncodeStatus::NotEncoded,
            "h264",
            2000,
            Some(10_368_000),
        )
        .await;
    let hit2 = f
        .lib_video(
            2,
            VideoStatus::Unorganized,
            EncodeStatus::NotEncoded,
            "HEVC",
            5000,
            Some(20_000_000),
        )
        .await;
    f.lib_video(
        3,
        VideoStatus::Stored,
        EncodeStatus::NotEncoded,
        "av1",
        5000,
        Some(20_000_000),
    )
    .await;
    f.lib_video(
        4,
        VideoStatus::Stored,
        EncodeStatus::NotEncoded,
        "h264",
        1999,
        Some(20_000_000),
    )
    .await;
    f.lib_video(
        5,
        VideoStatus::Stored,
        EncodeStatus::NotEncoded,
        "h264",
        5000,
        None,
    )
    .await;
    f.lib_video(
        6,
        VideoStatus::Stored,
        EncodeStatus::Done,
        "h264",
        5000,
        Some(20_000_000),
    )
    .await;
    // Not in the library: never selected, even though it matches the filter.
    f.lib_video(
        7,
        VideoStatus::SortQueued,
        EncodeStatus::NotEncoded,
        "h264",
        5000,
        Some(20_000_000),
    )
    .await;
    let filter = json!({
        "encode_status": ["NONE"], "min_size_bytes": 2000,
        "exclude_codec": ["av1"], "min_bits_per_pixel": 0.2
    });
    let r = f.select(json!({"action": "queue", "filter": filter})).await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert!(skipped(&body).is_empty());
    let sent = f.sent();
    let got: Vec<_> = sent.iter().map(|(_, d)| d["video_id"].clone()).collect();
    assert_eq!(got, [json!(ulid(1)), json!(ulid(2))]);
    let _ = (hit1, hit2);
    // An empty filter selects the whole library: encoded videos are reported as skipped.
    let r = f.select(json!({"action": "queue", "filter": {}})).await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert_eq!(skipped(&body).len(), 1);
    assert_eq!(skipped(&body)[0].1, "reencode_not_confirmed");
    assert_eq!(body["items"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn select_filter_accepts_include_hidden() {
    // `include_hidden` is part of `EncodeSelectionFilter` ("select all matches" with the Videos
    // switch on); the selection stays library-only, so hidden videos are never encoded.
    let f = fx().await;
    f.plain(1, VideoStatus::Stored, EncodeStatus::NotEncoded)
        .await;
    f.plain(2, VideoStatus::Rejected, EncodeStatus::NotEncoded)
        .await;
    for hidden in [true, false] {
        let r = f
            .select(json!({"action": "queue", "filter": {"include_hidden": hidden}}))
            .await;
        let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
        assert_eq!(body["items"].as_array().unwrap().len(), 1, "{hidden}");
    }
}

#[tokio::test]
async fn select_without_matches_is_202_with_empty_lists() {
    let f = fx().await;
    let r = f
        .select(json!({"action": "queue", "filter": {"codec": ["nothing"]}}))
        .await;
    let body = check(&f.api, "selectVideosForEncoding", &r, StatusCode::ACCEPTED);
    assert_eq!(body, json!({"items": [], "skipped": []}));
}

#[tokio::test]
async fn select_errors_are_400() {
    let f = fx().await;
    f.plain(1, VideoStatus::Stored, EncodeStatus::NotEncoded)
        .await;
    let ids: Vec<i64> = (1..=1001).collect();
    let bad = [
        json!({}),
        json!({"action": "queue"}),
        json!({"action": "queue", "video_ids": []}),
        json!({"action": "queue", "video_ids": [0]}),
        json!({"action": "queue", "video_ids": ids}),
        json!({"action": "queue", "video_ids": [1], "filter": {}}),
        json!({"action": "nope", "video_ids": [1]}),
        json!({"action": "exclude", "video_ids": [1], "profile": "av1-svt-essential"}),
        json!({"action": "include", "video_ids": [1], "profile": "av1-svt-essential"}),
        json!({"action": "queue", "video_ids": [1], "profile": "Not Valid"}),
        json!({"action": "queue", "video_ids": [1], "extra": true}),
        json!({"action": "queue", "filter": {"sort": "id"}}),
        json!({"action": "queue", "filter": {"limit": 5}}),
        json!({"action": "queue", "filter": {"nope": 1}}),
        json!({"action": "queue", "filter": {"encode_status": ["NOPE"]}}),
        json!({"action": "queue", "filter": {"min_size_bytes": -1}}),
        json!({"action": "queue", "filter": {"codec": {"a": 1}}}),
    ];
    for b in bad {
        let r = f.select(b.clone()).await;
        check(
            &f.api,
            "selectVideosForEncoding",
            &r,
            StatusCode::BAD_REQUEST,
        );
    }
    f.none_sent();
}

#[tokio::test]
async fn select_rejects_more_than_the_maximum_before_sending_anything() {
    let f = fx().await;
    f.app
        .writer
        .call(|conn| {
            for n in 0..=vp_catalog::api::encode::MAX_ENCODE_SELECTION {
                videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: ulid(1000 + u64::from(n)),
                        original_name: format!("m{n}.mkv"),
                        origin: "manual".into(),
                        origin_ref: None,
                        status: VideoStatus::Stored,
                        sha256_original: format!("sha-m{n}"),
                        created_at: T.into(),
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let r = f.select(json!({"action": "queue", "filter": {}})).await;
    check(
        &f.api,
        "selectVideosForEncoding",
        &r,
        StatusCode::BAD_REQUEST,
    );
    f.none_sent();
}

#[tokio::test]
async fn select_idempotency_key_returns_same_response_without_new_commands() {
    let f = fx().await;
    let v = f
        .plain(1, VideoStatus::Stored, EncodeStatus::NotEncoded)
        .await;
    let body = json!({"action": "queue", "video_ids": [v]});
    let first = f
        .post_key("/api/v1/videos/encode", "k1", Some(body.clone()))
        .await;
    let first = check(
        &f.api,
        "selectVideosForEncoding",
        &first,
        StatusCode::ACCEPTED,
    );
    let second = f.post_key("/api/v1/videos/encode", "k1", Some(body)).await;
    let second = check(
        &f.api,
        "selectVideosForEncoding",
        &second,
        StatusCode::ACCEPTED,
    );
    assert_eq!(first, second);
    assert_eq!(f.app.publisher.commands().len(), 1);
}

#[tokio::test]
async fn select_without_command_bus_is_503() {
    let f = fx().await;
    let v = f
        .plain(1, VideoStatus::Stored, EncodeStatus::NotEncoded)
        .await;
    f.app
        .publisher
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let r = f.select(json!({"action": "queue", "video_ids": [v]})).await;
    check(
        &f.api,
        "selectVideosForEncoding",
        &r,
        StatusCode::SERVICE_UNAVAILABLE,
    );
}

#[tokio::test]
async fn select_requires_login() {
    let f = fx().await;
    let r = send(
        &f.app.router,
        Method::POST,
        "/api/v1/videos/encode",
        None,
        Some(json!({"action": "queue", "video_ids": [1]})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn retry_of_failed_library_encode_publishes_encode_stage() {
    let f = fx().await;
    let id = f.plain(1, VideoStatus::Stored, EncodeStatus::Failed).await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
        .await;
    accepted(&f, "retryVideoJob", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.job.retry");
    assert_eq!(env["data"]["stage"], "encode");
    assert_eq!(env["data"]["orphaned"], false);
}

#[tokio::test]
async fn retry_of_orphaned_library_encode_is_flagged() {
    let f = fx().await;
    // `updated_at` is far in the past and no encoder reports progress.
    let id = f
        .plain(1, VideoStatus::Unorganized, EncodeStatus::Encoding)
        .await;
    let r = f
        .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
        .await;
    accepted(&f, "retryVideoJob", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["stage"], "encode");
    assert_eq!(env["data"]["orphaned"], true);

    // With live progress the encode is not orphaned.
    let id2 = f
        .plain(2, VideoStatus::Stored, EncodeStatus::Encoding)
        .await;
    record_progress_for(&f, &ulid(2)).await;
    let r = f
        .post(&format!("/api/v1/videos/{id2}/jobs/retry"), None)
        .await;
    accepted(&f, "retryVideoJob", &r);
    let sent = f.app.publisher.commands();
    let last = serde_json::to_value(&sent.last().unwrap().2).unwrap();
    assert_eq!(last["data"]["orphaned"], false);
}

#[tokio::test]
async fn retry_of_library_video_without_failed_encode_is_409() {
    let f = fx().await;
    for (n, enc) in [
        EncodeStatus::NotEncoded,
        EncodeStatus::Done,
        EncodeStatus::Queued,
        EncodeStatus::Skipped,
        EncodeStatus::Excluded,
    ]
    .into_iter()
    .enumerate()
    {
        let id = f.plain(n as u64 + 1, VideoStatus::Stored, enc).await;
        let r = f
            .post(&format!("/api/v1/videos/{id}/jobs/retry"), None)
            .await;
        check(&f.api, "retryVideoJob", &r, StatusCode::CONFLICT);
    }
    f.none_sent();
}

#[tokio::test]
async fn cancel_of_queued_or_running_library_encode() {
    let f = fx().await;
    for (n, (status, enc)) in [
        (VideoStatus::Stored, EncodeStatus::Queued),
        (VideoStatus::Stored, EncodeStatus::Encoding),
        (VideoStatus::Unorganized, EncodeStatus::Queued),
    ]
    .into_iter()
    .enumerate()
    {
        let id = f.plain(n as u64 + 1, status, enc).await;
        let r = f
            .post(&format!("/api/v1/videos/{id}/jobs/cancel"), None)
            .await;
        accepted(&f, "cancelVideoJob", &r);
    }
    let sent = f.sent();
    assert_eq!(sent.len(), 3);
    assert!(
        sent.iter()
            .all(|(s, d)| s == "vp.job.cancel" && d["stage"] == "encode")
    );
}

#[tokio::test]
async fn cancel_of_library_video_without_active_encode_is_409() {
    let f = fx().await;
    for (n, enc) in [
        EncodeStatus::NotEncoded,
        EncodeStatus::Done,
        EncodeStatus::Failed,
        EncodeStatus::Excluded,
    ]
    .into_iter()
    .enumerate()
    {
        let id = f.plain(n as u64 + 1, VideoStatus::Stored, enc).await;
        let r = f
            .post(&format!("/api/v1/videos/{id}/jobs/cancel"), None)
            .await;
        check(&f.api, "cancelVideoJob", &r, StatusCode::CONFLICT);
    }
    f.none_sent();
}

// ───────────────────────────── Umbenennen ─────────────────────────────

async fn stored_video(f: &Fx, n: u64, path: &str) -> i64 {
    let id = f.video(n, VideoStatus::Stored).await;
    let path = path.to_owned();
    f.app
        .writer
        .call(move |conn| videos::set_stored(conn, id, Some(&path), None, T))
        .await
        .unwrap();
    id
}

async fn rename(f: &Fx, id: impl std::fmt::Display, title: &str) -> Resp {
    f.post(
        &format!("/api/v1/videos/{id}/rename"),
        Some(json!({"title": title})),
    )
    .await
}

fn code(r: &Resp) -> String {
    r.json()["code"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn rename_publishes_one_valid_command() {
    let f = fx().await;
    let id = stored_video(&f, 1, "library/a/Alice/Alt.mp4").await;
    // NFD input ("e" + combining acute) must arrive as NFC.
    let r = rename(&f, id, "Cafe\u{301}").await;
    accepted(&f, "renameVideo", &r);
    let (subject, env) = f.one_command();
    assert_eq!(subject, "vp.library.rename");
    assert_eq!(env["data"]["title"], "Caf\u{e9}");
    assert_eq!(env["data"]["video_id"], ulid(1));
}

#[tokio::test]
async fn rename_state_errors_are_409_not_in_library() {
    let f = fx().await;
    let un = f.video(1, VideoStatus::Unorganized).await;
    let queued = f.video(2, VideoStatus::SortQueued).await;
    let no_path = f.video(3, VideoStatus::Stored).await;
    let replaced = stored_video(&f, 4, "library/a/Alice/R.mp4").await;
    let other = stored_video(&f, 5, "library/a/Alice/S.mp4").await;
    f.app
        .writer
        .call(move |conn| videos::set_replaced_by(conn, replaced, Some(other), T))
        .await
        .unwrap();
    for id in [un, queued, no_path, replaced] {
        let r = rename(&f, id, "Neu").await;
        check(&f.api, "renameVideo", &r, StatusCode::CONFLICT);
        assert_eq!(code(&r), "not_in_library", "video {id}");
    }
    f.none_sent();
}

#[tokio::test]
async fn rename_unknown_video_and_bad_body() {
    let f = fx().await;
    let id = stored_video(&f, 1, "library/a/Alice/Alt.mp4").await;
    let r = rename(&f, 999, "Neu").await;
    check(&f.api, "renameVideo", &r, StatusCode::NOT_FOUND);
    let r = rename(&f, "abc", "Neu").await;
    check(&f.api, "renameVideo", &r, StatusCode::NOT_FOUND);
    let uri = format!("/api/v1/videos/{id}/rename");
    for body in [
        None,
        Some(json!({})),
        Some(json!({"title": "x", "extra": 1})),
    ] {
        let r = f.post(&uri, body).await;
        check(&f.api, "renameVideo", &r, StatusCode::BAD_REQUEST);
    }
    f.none_sent();
}

#[tokio::test]
async fn rename_invalid_names_are_400_invalid_name() {
    let f = fx().await;
    let id = stored_video(&f, 1, "library/a/Alice/Alt.mp4").await;
    let long = "x".repeat(300);
    let too_long = "y".repeat(1100);
    for t in ["a/b", "con", ".hidden", "", "trail.", &long, &too_long] {
        let r = rename(&f, id, t).await;
        check(&f.api, "renameVideo", &r, StatusCode::BAD_REQUEST);
        assert_eq!(code(&r), "invalid_name", "{t:?}");
    }
    f.none_sent();
}

#[tokio::test]
async fn rename_unchanged_and_target_exists_are_409() {
    let f = fx().await;
    let id = stored_video(&f, 1, "library/a/Alice/Alt.mp4").await;
    stored_video(&f, 2, "library/a/Alice/Belegt.mp4").await;
    stored_video(&f, 3, "library/a/Alice/Sub/Tief.mp4").await;
    stored_video(&f, 4, "library/a/Alice2/Nachbar.mp4").await;
    let r = rename(&f, id, "Alt").await;
    check(&f.api, "renameVideo", &r, StatusCode::CONFLICT);
    assert_eq!(code(&r), "unchanged");
    for t in ["Belegt", "belegt"] {
        let r = rename(&f, id, t).await;
        check(&f.api, "renameVideo", &r, StatusCode::CONFLICT);
        assert_eq!(code(&r), "target_exists", "{t}");
    }
    f.none_sent();
    // Other folders and sub-folders do not collide.
    for t in ["Tief", "Nachbar"] {
        let r = rename(&f, id, t).await;
        accepted(&f, "renameVideo", &r);
    }
}

#[tokio::test]
async fn rename_case_only_of_own_video_is_accepted() {
    let f = fx().await;
    let id = stored_video(&f, 1, "library/a/Alice/alt.mp4").await;
    let r = rename(&f, id, "Alt").await;
    accepted(&f, "renameVideo", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["title"], "Alt");
}

#[tokio::test]
async fn rename_idempotency_key_replays_response() {
    let f = fx().await;
    let id = stored_video(&f, 1, "library/a/Alice/Alt.mp4").await;
    let uri = format!("/api/v1/videos/{id}/rename");
    let first = f
        .post_key(&uri, "key-r", Some(json!({"title": "Neu"})))
        .await;
    let second = f
        .post_key(&uri, "key-r", Some(json!({"title": "Neu"})))
        .await;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    assert_eq!(first.body, second.body);
    f.one_command();
}

#[tokio::test]
async fn assign_strict_name_passes_flag_and_normalizes() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Unorganized).await;
    f.app
        .writer
        .call(move |conn| videos::set_stored(conn, id, Some("library/_Unsortiert/v1.mp4"), None, T))
        .await
        .unwrap();
    let a = f.artist("Alice").await;
    let uri = format!("/api/v1/unsorted/{id}/assign");
    let r = f
        .post(
            &uri,
            Some(json!({"artist_id": a, "title": "Cafe\u{301}", "strict_name": true})),
        )
        .await;
    accepted(&f, "assignUnsorted", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["strict_name"], true);
    assert_eq!(env["data"]["title"], "Caf\u{e9}");
}

#[tokio::test]
async fn assign_strict_name_invalid_is_400_and_default_is_not_strict() {
    let f = fx().await;
    let id = f.video(1, VideoStatus::Unorganized).await;
    f.app
        .writer
        .call(move |conn| videos::set_stored(conn, id, Some("library/_Unsortiert/v1.mp4"), None, T))
        .await
        .unwrap();
    let a = f.artist("Alice").await;
    let uri = format!("/api/v1/unsorted/{id}/assign");
    let r = f
        .post(
            &uri,
            Some(json!({"artist_id": a, "title": "a/b", "strict_name": true})),
        )
        .await;
    check(&f.api, "assignUnsorted", &r, StatusCode::BAD_REQUEST);
    assert_eq!(code(&r), "invalid_name");
    f.none_sent();
    let r = f
        .post(&uri, Some(json!({"artist_id": a, "title": "a/b"})))
        .await;
    accepted(&f, "assignUnsorted", &r);
    let (_, env) = f.one_command();
    assert_eq!(env["data"]["strict_name"], false);
    assert_eq!(env["data"]["title"], "a/b");
}
