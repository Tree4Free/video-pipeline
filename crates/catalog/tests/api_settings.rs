//! Settings API (issue #15): read, write with optimistic lock, validation, history, restore and
//! the sorter live test. The KV bucket is replaced by the in-memory store, NATS by the mock
//! publisher. Every response is checked against the OpenAPI document.

mod support;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use support::*;
use vp_catalog::db::artists::{self, NewArtist};

struct Fx {
    app: TestApp,
    cookie: String,
    api: OpenApi,
}

async fn fx() -> Fx {
    fx_with(test_app()).await
}

async fn fx_with(app: TestApp) -> Fx {
    let cookie = login(&app.router).await;
    Fx {
        app,
        cookie,
        api: OpenApi::load(),
    }
}

impl Fx {
    async fn req(&self, m: Method, uri: &str, if_match: Option<&str>, body: Option<Value>) -> Resp {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let mut b = axum::http::Request::builder()
            .method(m)
            .uri(uri)
            .header("cookie", &self.cookie);
        if let Some(v) = if_match {
            b = b.header("if-match", v);
        }
        let req = match body {
            Some(v) => b
                .header("content-type", "application/json")
                .body(axum::body::Body::from(v.to_string())),
            None => b.body(axum::body::Body::empty()),
        }
        .unwrap();
        let resp = self.app.router.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        Resp {
            status: parts.status,
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes().to_vec(),
        }
    }

    async fn put(&self, key: &str, if_match: Option<&str>, body: Value) -> Resp {
        self.req(
            Method::PUT,
            &format!("/api/v1/settings/{key}"),
            if_match,
            Some(body),
        )
        .await
    }

    /// First write of a key; returns the revision.
    async fn create(&self, key: &str, value: Value) -> u64 {
        let r = self.put(key, None, json!({ "value": value })).await;
        let b = check(&self.api, "putSettings", &r, StatusCode::OK);
        b["revision"].as_u64().unwrap()
    }

    async fn event_count(&self) -> i64 {
        self.app
            .writer
            .call(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM events WHERE type = 'config.changed'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The one published `vp.config.changed` event (schema-checked); clears the mock.
    fn one_event(&self) -> vp_common::generated::Envelope {
        let sent = self.app.publisher.commands();
        assert_eq!(sent.len(), 1, "expected exactly one event: {sent:?}");
        assert_eq!(sent[0].0, "vp.config.changed");
        assert_valid_event(&sent[0].2);
        let env = sent[0].2.clone();
        self.app.publisher.sent.lock().unwrap().clear();
        env
    }
}

// ───────────────────────────── read ─────────────────────────────

#[tokio::test]
async fn unauthenticated_is_401() {
    let app = test_app();
    for (m, uri) in [
        (Method::GET, "/api/v1/settings"),
        (Method::GET, "/api/v1/settings/sorter"),
        (Method::PUT, "/api/v1/settings/sorter"),
        (Method::GET, "/api/v1/settings/sorter/history"),
        (Method::POST, "/api/v1/settings/sorter/test"),
    ] {
        let r = send(&app.router, m, uri, None, None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn empty_bucket_lists_nothing_and_get_is_404() {
    let f = fx().await;
    let r = f.req(Method::GET, "/api/v1/settings", None, None).await;
    let b = check(&f.api, "listSettings", &r, StatusCode::OK);
    assert_eq!(b["items"], json!([]));
    let r = f
        .req(Method::GET, "/api/v1/settings/sorter", None, None)
        .await;
    check(&f.api, "getSettings", &r, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unknown_key_is_404_everywhere() {
    let f = fx().await;
    for (m, uri, op) in [
        (Method::GET, "/api/v1/settings/bogus", "getSettings"),
        (
            Method::GET,
            "/api/v1/settings/bogus/history",
            "listSettingsHistory",
        ),
        (
            Method::GET,
            "/api/v1/settings/bogus/history/3",
            "getSettingsRevision",
        ),
    ] {
        let r = f.req(m, uri, None, None).await;
        check(&f.api, op, &r, StatusCode::NOT_FOUND);
    }
    let r = f.put("bogus", None, json!({ "value": {} })).await;
    check(&f.api, "putSettings", &r, StatusCode::NOT_FOUND);
    let r = f
        .req(
            Method::POST,
            "/api/v1/settings/bogus/history/3/restore",
            Some("\"1\""),
            None,
        )
        .await;
    check(&f.api, "restoreSettingsRevision", &r, StatusCode::NOT_FOUND);
    assert!(f.app.publisher.commands().is_empty());
}

// ───────────────────────────── write ─────────────────────────────

#[tokio::test]
async fn first_write_then_update_with_etag() {
    let f = fx().await;
    let r = f
        .put(
            "sorter",
            None,
            json!({ "value": { "library_root": "lib" }, "comment": "first" }),
        )
        .await;
    let b = check(&f.api, "putSettings", &r, StatusCode::OK);
    let rev1 = b["revision"].as_u64().unwrap();
    assert_eq!(b["key"], "sorter");
    assert_eq!(b["value"], json!({ "library_root": "lib" }));
    assert_eq!(b["updated_by"], USER);
    assert_eq!(b["comment"], "first");
    assert_eq!(b["schema_ref"], "schemas/config/sorter.schema.json");
    assert_eq!(r.header("etag"), Some(format!("\"{rev1}\"").as_str()));

    let ev = f.one_event();
    assert_eq!(ev.data["key"], "sorter");
    assert_eq!(ev.data["revision"], rev1);
    assert_eq!(ev.data["changed_by"], USER);
    assert_eq!(ev.data["changed_paths"], json!(["/library_root"]));
    assert!(ev.data.get("previous_revision").is_none());
    assert!(ev.data.get("restored_from_revision").is_none());

    // GET shows the same state, the list contains the key.
    let g = f
        .req(Method::GET, "/api/v1/settings/sorter", None, None)
        .await;
    assert_eq!(check(&f.api, "getSettings", &g, StatusCode::OK), b);
    assert_eq!(g.header("etag"), r.header("etag"));
    let l = f.req(Method::GET, "/api/v1/settings", None, None).await;
    let l = check(&f.api, "listSettings", &l, StatusCode::OK);
    assert_eq!(l["items"].as_array().unwrap().len(), 1);

    // Update with the current revision.
    let r = f
        .put(
            "sorter",
            Some(&format!("\"{rev1}\"")),
            json!({ "value": { "library_root": "lib2", "other_group": "xyz" } }),
        )
        .await;
    let b2 = check(&f.api, "putSettings", &r, StatusCode::OK);
    let rev2 = b2["revision"].as_u64().unwrap();
    assert!(rev2 > rev1);
    let ev = f.one_event();
    assert_eq!(ev.data["previous_revision"], rev1);
    assert_eq!(
        ev.data["changed_paths"],
        json!(["/library_root", "/other_group"])
    );
    // One event-log row per change, one history row per change.
    assert_eq!(f.event_count().await, 2);
}

#[tokio::test]
async fn bare_and_weak_if_match_are_accepted() {
    let f = fx().await;
    let mut rev = f.create("encoder", json!({})).await;
    for tag in [|r: u64| r.to_string(), |r: u64| format!("W/\"{r}\"")] {
        let r = f
            .put("encoder", Some(&tag(rev)), json!({ "value": {} }))
            .await;
        rev = check(&f.api, "putSettings", &r, StatusCode::OK)["revision"]
            .as_u64()
            .unwrap();
    }
}

#[tokio::test]
async fn stale_or_missing_if_match_is_412() {
    let f = fx().await;
    let rev1 = f.create("sorter", json!({ "library_root": "a" })).await;
    let r = f
        .put(
            "sorter",
            Some(&format!("\"{rev1}\"")),
            json!({ "value": { "library_root": "b" } }),
        )
        .await;
    check(&f.api, "putSettings", &r, StatusCode::OK);
    f.app.publisher.sent.lock().unwrap().clear();

    // Stale revision.
    let r = f
        .put(
            "sorter",
            Some(&format!("\"{rev1}\"")),
            json!({ "value": { "library_root": "c" } }),
        )
        .await;
    check(&f.api, "putSettings", &r, StatusCode::PRECONDITION_FAILED);
    // Existing key without If-Match.
    let r = f
        .put("sorter", None, json!({ "value": { "library_root": "c" } }))
        .await;
    check(&f.api, "putSettings", &r, StatusCode::PRECONDITION_FAILED);
    // Unknown key with If-Match.
    let r = f
        .put("catalog", Some("\"5\""), json!({ "value": {} }))
        .await;
    check(&f.api, "putSettings", &r, StatusCode::PRECONDITION_FAILED);
    // Nothing was written or published.
    assert!(f.app.publisher.commands().is_empty());
    let g = f
        .req(Method::GET, "/api/v1/settings/sorter", None, None)
        .await;
    let g = check(&f.api, "getSettings", &g, StatusCode::OK);
    assert_eq!(g["value"], json!({ "library_root": "b" }));
}

#[tokio::test]
async fn invalid_value_is_422_with_pointers_and_writes_nothing() {
    let f = fx().await;
    let r = f
        .put(
            "sorter",
            None,
            json!({ "value": { "separators": "not-a-list", "bogus_field": 1 } }),
        )
        .await;
    let p = check(&f.api, "putSettings", &r, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.header("content-type"), Some("application/problem+json"));
    let errors = p["errors"].as_array().unwrap();
    assert!(!errors.is_empty());
    assert!(
        errors.iter().any(|e| e["pointer"] == "/separators"),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .all(|e| e["message"].as_str().unwrap().len() > 3)
    );
    assert!(p["detail"].as_str().unwrap().contains("invalid"));
    // Not an object at all.
    let r = f.put("sorter", None, json!({ "value": [1, 2] })).await;
    let p = check(&f.api, "putSettings", &r, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(p["errors"][0]["pointer"], "");
    assert!(f.app.publisher.commands().is_empty());
    assert_eq!(f.event_count().await, 0);
    let g = f
        .req(Method::GET, "/api/v1/settings/sorter", None, None)
        .await;
    check(&f.api, "getSettings", &g, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_requests_are_400() {
    let f = fx().await;
    let rev = f.create("sorter", json!({})).await;
    let ok = format!("\"{rev}\"");
    for (if_match, body) in [
        ("\"abc\"", json!({ "value": {} })),
        ("\"0\"", json!({ "value": {} })),
        (ok.as_str(), json!({ "value": {}, "extra": 1 })),
        (ok.as_str(), json!({})),
        (
            ok.as_str(),
            json!({ "value": {}, "comment": "x".repeat(501) }),
        ),
    ] {
        let r = f.put("sorter", Some(if_match), body).await;
        check(&f.api, "putSettings", &r, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn store_without_nats_is_503() {
    let f = fx_with(test_app_without_config_store()).await;
    let r = f.req(Method::GET, "/api/v1/settings", None, None).await;
    check(&f.api, "listSettings", &r, StatusCode::SERVICE_UNAVAILABLE);
    let r = f
        .req(Method::GET, "/api/v1/settings/sorter", None, None)
        .await;
    check(&f.api, "getSettings", &r, StatusCode::SERVICE_UNAVAILABLE);
    let r = f.put("sorter", None, json!({ "value": {} })).await;
    check(&f.api, "putSettings", &r, StatusCode::SERVICE_UNAVAILABLE);
    assert!(f.app.publisher.commands().is_empty());
}

#[tokio::test]
async fn publish_failure_after_kv_write_keeps_the_change() {
    use std::sync::Arc;
    let publisher = Arc::new(vp_catalog::api::commands::UnavailableCommandPublisher::default());
    let f = fx_with(test_app_with_commands(publisher)).await;
    let r = f
        .put("sorter", None, json!({ "value": { "library_root": "x" } }))
        .await;
    let b = check(&f.api, "putSettings", &r, StatusCode::OK);
    // History row exists although the event could not be published.
    let h = f
        .req(Method::GET, "/api/v1/settings/sorter/history", None, None)
        .await;
    let h = check(&f.api, "listSettingsHistory", &h, StatusCode::OK);
    assert_eq!(h["items"][0]["revision"], b["revision"]);
    assert_eq!(f.event_count().await, 0);
}

// ───────────────────────────── history / restore ─────────────────────────────

#[tokio::test]
async fn history_lists_newest_first_and_pages() {
    let f = fx().await;
    let mut rev = f.create("sorter", json!({ "library_root": "v1" })).await;
    for n in 2..=4 {
        let r = f
            .put(
                "sorter",
                Some(&format!("\"{rev}\"")),
                json!({ "value": { "library_root": format!("v{n}") }, "comment": format!("c{n}") }),
            )
            .await;
        rev = check(&f.api, "putSettings", &r, StatusCode::OK)["revision"]
            .as_u64()
            .unwrap();
    }
    let r = f
        .req(
            Method::GET,
            "/api/v1/settings/sorter/history?limit=3",
            None,
            None,
        )
        .await;
    let p = check(&f.api, "listSettingsHistory", &r, StatusCode::OK);
    assert_eq!(p["total"], 4);
    let items = p["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["revision"], rev);
    assert_eq!(items[0]["comment"], "c4");
    assert_eq!(items[0]["operation"], "put");
    assert_eq!(items[0]["updated_by"], USER);
    let revs: Vec<u64> = items
        .iter()
        .map(|i| i["revision"].as_u64().unwrap())
        .collect();
    assert!(revs.windows(2).all(|w| w[0] > w[1]));
    let cursor = p["next_cursor"].as_str().unwrap();
    let r = f
        .req(
            Method::GET,
            &format!("/api/v1/settings/sorter/history?limit=3&cursor={cursor}"),
            None,
            None,
        )
        .await;
    let p2 = check(&f.api, "listSettingsHistory", &r, StatusCode::OK);
    assert_eq!(p2["items"].as_array().unwrap().len(), 1);
    assert!(p2["next_cursor"].is_null());
    // Other keys have an empty history.
    let r = f
        .req(Method::GET, "/api/v1/settings/encoder/history", None, None)
        .await;
    let e = check(&f.api, "listSettingsHistory", &r, StatusCode::OK);
    assert_eq!(e["items"], json!([]));
    // Bad cursor.
    let r = f
        .req(
            Method::GET,
            "/api/v1/settings/sorter/history?cursor=%25%25",
            None,
            None,
        )
        .await;
    check(&f.api, "listSettingsHistory", &r, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn read_old_revision() {
    let f = fx().await;
    let rev1 = f.create("sorter", json!({ "library_root": "old" })).await;
    let r = f
        .put(
            "sorter",
            Some(&format!("\"{rev1}\"")),
            json!({ "value": { "library_root": "new" } }),
        )
        .await;
    check(&f.api, "putSettings", &r, StatusCode::OK);
    let r = f
        .req(
            Method::GET,
            &format!("/api/v1/settings/sorter/history/{rev1}"),
            None,
            None,
        )
        .await;
    let b = check(&f.api, "getSettingsRevision", &r, StatusCode::OK);
    assert_eq!(b["revision"], rev1);
    assert_eq!(b["value"], json!({ "library_root": "old" }));
    for uri in [
        "/api/v1/settings/sorter/history/999999",
        "/api/v1/settings/sorter/history/0",
        "/api/v1/settings/sorter/history/abc",
        // Revision of another key.
        &format!("/api/v1/settings/encoder/history/{rev1}"),
    ] {
        let r = f.req(Method::GET, uri, None, None).await;
        check(&f.api, "getSettingsRevision", &r, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn restore_writes_old_value_as_new_revision() {
    let f = fx().await;
    let rev1 = f
        .create(
            "sorter",
            json!({ "library_root": "old", "other_group": "x" }),
        )
        .await;
    let r = f
        .put(
            "sorter",
            Some(&format!("\"{rev1}\"")),
            json!({ "value": { "library_root": "new" } }),
        )
        .await;
    let rev2 = check(&f.api, "putSettings", &r, StatusCode::OK)["revision"]
        .as_u64()
        .unwrap();
    f.app.publisher.sent.lock().unwrap().clear();

    let r = f
        .req(
            Method::POST,
            &format!("/api/v1/settings/sorter/history/{rev1}/restore"),
            Some(&format!("\"{rev2}\"")),
            None,
        )
        .await;
    let b = check(&f.api, "restoreSettingsRevision", &r, StatusCode::OK);
    let rev3 = b["revision"].as_u64().unwrap();
    assert!(rev3 > rev2);
    assert_eq!(
        b["value"],
        json!({ "library_root": "old", "other_group": "x" })
    );
    assert_eq!(r.header("etag"), Some(format!("\"{rev3}\"").as_str()));

    let ev = f.one_event();
    assert_eq!(ev.data["restored_from_revision"], rev1);
    assert_eq!(ev.data["previous_revision"], rev2);
    assert_eq!(ev.data["revision"], rev3);
    assert_eq!(
        ev.data["changed_paths"],
        json!(["/library_root", "/other_group"])
    );

    // History: three revisions, the newest is the restore.
    let h = f
        .req(Method::GET, "/api/v1/settings/sorter/history", None, None)
        .await;
    let h = check(&f.api, "listSettingsHistory", &h, StatusCode::OK);
    assert_eq!(h["total"], 3);
    assert_eq!(h["items"][0]["operation"], "restore");
    assert_eq!(h["items"][0]["restored_from"], rev1);
    assert_eq!(h["items"][1]["operation"], "put");
    assert!(h["items"][1]["restored_from"].is_null());
    // The current value is the old one.
    let g = f
        .req(Method::GET, "/api/v1/settings/sorter", None, None)
        .await;
    let g = check(&f.api, "getSettings", &g, StatusCode::OK);
    assert_eq!(g["revision"], rev3);
    assert_eq!(g["value"], b["value"]);
    assert_eq!(f.event_count().await, 3);
}

#[tokio::test]
async fn restore_errors() {
    let f = fx().await;
    let rev1 = f.create("sorter", json!({ "library_root": "a" })).await;
    let rev2 = {
        let r = f
            .put(
                "sorter",
                Some(&format!("\"{rev1}\"")),
                json!({ "value": { "library_root": "b" } }),
            )
            .await;
        check(&f.api, "putSettings", &r, StatusCode::OK)["revision"]
            .as_u64()
            .unwrap()
    };
    f.app.publisher.sent.lock().unwrap().clear();
    let uri = format!("/api/v1/settings/sorter/history/{rev1}/restore");
    // Stale If-Match.
    let r = f
        .req(Method::POST, &uri, Some(&format!("\"{rev1}\"")), None)
        .await;
    check(
        &f.api,
        "restoreSettingsRevision",
        &r,
        StatusCode::PRECONDITION_FAILED,
    );
    // Missing If-Match.
    let r = f.req(Method::POST, &uri, None, None).await;
    check(
        &f.api,
        "restoreSettingsRevision",
        &r,
        StatusCode::PRECONDITION_FAILED,
    );
    // Garbage If-Match.
    let r = f.req(Method::POST, &uri, Some("nope"), None).await;
    check(
        &f.api,
        "restoreSettingsRevision",
        &r,
        StatusCode::BAD_REQUEST,
    );
    // Unknown revision.
    let r = f
        .req(
            Method::POST,
            "/api/v1/settings/sorter/history/424242/restore",
            Some(&format!("\"{rev2}\"")),
            None,
        )
        .await;
    check(&f.api, "restoreSettingsRevision", &r, StatusCode::NOT_FOUND);
    assert!(f.app.publisher.commands().is_empty());
}

#[tokio::test]
async fn restore_revalidates_against_the_current_schema() {
    let f = fx().await;
    let rev1 = f.create("sorter", json!({ "library_root": "a" })).await;
    // A revision that is no longer valid (e.g. the schema got stricter since).
    f.app
        .writer
        .call(|c| {
            c.execute(
                "UPDATE config_revisions SET value = ?1 WHERE key = 'sorter'",
                [r#"{"separators": 5}"#],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    f.app.publisher.sent.lock().unwrap().clear();
    let r = f
        .req(
            Method::POST,
            &format!("/api/v1/settings/sorter/history/{rev1}/restore"),
            Some(&format!("\"{rev1}\"")),
            None,
        )
        .await;
    let p = check(
        &f.api,
        "restoreSettingsRevision",
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    assert!(!p["errors"].as_array().unwrap().is_empty());
    assert!(f.app.publisher.commands().is_empty());
}

// ───────────────────── retired keys of an old stored state (#340) ─────────────────────

fn legacy_encoder() -> Value {
    json!({
        "parallel_jobs": 2,
        "skip_if_already_efficient": false,
        "already_efficient": { "video_codecs": ["av1"], "max_bits_per_pixel_frame": 0.1 }
    })
}

#[tokio::test]
async fn get_hides_retired_keys_of_a_stored_state() {
    use vp_catalog::settings::ConfigStore;
    let f = fx().await;
    f.app
        .config_store
        .put("encoder", legacy_encoder().to_string().into_bytes(), None)
        .await
        .unwrap();
    let g = f
        .req(Method::GET, "/api/v1/settings/encoder", None, None)
        .await;
    let g = check(&f.api, "getSettings", &g, StatusCode::OK);
    assert_eq!(g["value"], json!({ "parallel_jobs": 2 }));
    let l = f.req(Method::GET, "/api/v1/settings", None, None).await;
    let l = check(&f.api, "listSettings", &l, StatusCode::OK);
    assert_eq!(l["items"][0]["value"], json!({ "parallel_jobs": 2 }));
}

#[tokio::test]
async fn put_of_a_legacy_state_stores_it_without_retired_keys() {
    use vp_catalog::settings::ConfigStore;
    let f = fx().await;
    let rev = f
        .app
        .config_store
        .put("encoder", legacy_encoder().to_string().into_bytes(), None)
        .await
        .unwrap();
    let r = f
        .put(
            "encoder",
            Some(&format!("\"{rev}\"")),
            json!({ "value": legacy_encoder() }),
        )
        .await;
    let b = check(&f.api, "putSettings", &r, StatusCode::OK);
    assert_eq!(b["value"], json!({ "parallel_jobs": 2 }));
    let stored = f.app.config_store.get("encoder").await.unwrap().unwrap();
    let stored: Value = serde_json::from_slice(&stored.value).unwrap();
    assert_eq!(stored, json!({ "parallel_jobs": 2 }));
    let ev = f.one_event();
    assert!(ev.data.get("changed_paths").is_none_or(|p| p == &json!([])));

    // A real change only reports the real path.
    let rev = b["revision"].as_u64().unwrap();
    let mut changed = legacy_encoder();
    changed["parallel_jobs"] = json!(4);
    let r = f
        .put(
            "encoder",
            Some(&format!("\"{rev}\"")),
            json!({ "value": changed }),
        )
        .await;
    check(&f.api, "putSettings", &r, StatusCode::OK);
    assert_eq!(
        f.one_event().data["changed_paths"],
        json!(["/parallel_jobs"])
    );
}

#[tokio::test]
async fn restore_of_a_revision_with_retired_keys_works() {
    let f = fx().await;
    let rev1 = f.create("encoder", json!({ "parallel_jobs": 2 })).await;
    let r = f
        .put(
            "encoder",
            Some(&format!("\"{rev1}\"")),
            json!({ "value": { "parallel_jobs": 3 } }),
        )
        .await;
    let rev2 = check(&f.api, "putSettings", &r, StatusCode::OK)["revision"]
        .as_u64()
        .unwrap();
    let legacy = legacy_encoder().to_string();
    f.app
        .writer
        .call(move |c| {
            c.execute(
                "UPDATE config_revisions SET value = ?1 WHERE key = 'encoder' AND revision = ?2",
                rusqlite::params![legacy, i64::try_from(rev1).unwrap()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    // History stays truthful ...
    let h = f
        .req(
            Method::GET,
            &format!("/api/v1/settings/encoder/history/{rev1}"),
            None,
            None,
        )
        .await;
    let h = check(&f.api, "getSettingsRevision", &h, StatusCode::OK);
    assert!(h["value"].get("already_efficient").is_some());
    // ... but a restore writes the normalized value.
    let r = f
        .req(
            Method::POST,
            &format!("/api/v1/settings/encoder/history/{rev1}/restore"),
            Some(&format!("\"{rev2}\"")),
            None,
        )
        .await;
    let b = check(&f.api, "restoreSettingsRevision", &r, StatusCode::OK);
    assert_eq!(b["value"], json!({ "parallel_jobs": 2 }));
}

// ───────────────────────────── sorter live test ─────────────────────────────

async fn add_artist(f: &Fx, name: &str, key: &str, aliases: &[&str]) {
    let (name, key) = (name.to_owned(), key.to_owned());
    let aliases: Vec<String> = aliases.iter().map(|s| (*s).to_owned()).collect();
    f.app
        .writer
        .call(move |c| {
            let id = artists::insert(
                c,
                &NewArtist {
                    name,
                    match_key: key,
                    source: "manual".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )?;
            for a in aliases {
                artists::add_alias(c, &a, id)?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

async fn sort_test(f: &Fx, body: Value) -> Resp {
    f.req(
        Method::POST,
        "/api/v1/settings/sorter/test",
        None,
        Some(body),
    )
    .await
}

#[tokio::test]
async fn sort_test_covers_the_naming_rules() {
    let f = fx().await;
    add_artist(&f, "Lena Muster", "lena muster", &["lm"]).await;
    let r = sort_test(
        &f,
        json!({ "names": [
            "Lena Muster - Sommerlied.mp4",
            "Neue Band - Hit.mkv",
            "Lena Muster Winterlied.mp4",
            "LM - Kurz.mp4",
            "Irgendwas ohne Künstler.mp4",
        ]}),
    )
    .await;
    let b = check(&f.api, "testSortRules", &r, StatusCode::OK);
    let res = b["results"].as_array().unwrap();
    assert_eq!(res.len(), 5);

    // Separator rule, known artist.
    assert_eq!(res[0]["name"], "Lena Muster - Sommerlied.mp4");
    assert_eq!(res[0]["rule"], "separator");
    assert_eq!(res[0]["artist"], "Lena Muster");
    assert_eq!(res[0]["artist_is_new"], false);
    assert_eq!(res[0]["title"], "Sommerlied");
    assert_eq!(res[0]["group"], "jkl");
    assert_eq!(
        res[0]["target_path"],
        "library/jkl/Lena Muster/Sommerlied.mp4"
    );
    assert!(res[0]["matched_alias"].is_null());

    // Separator rule, unknown artist: would be created.
    assert_eq!(res[1]["rule"], "separator");
    assert_eq!(res[1]["artist"], "Neue Band");
    assert_eq!(res[1]["artist_is_new"], true);
    assert_eq!(res[1]["group"], "mno");

    // Artist list rule (no separator).
    assert_eq!(res[2]["rule"], "artist_list");
    assert_eq!(res[2]["artist"], "Lena Muster");
    assert_eq!(res[2]["title"], "Winterlied");
    assert_eq!(res[2]["artist_is_new"], false);

    // Alias resolves to the main name.
    assert_eq!(res[3]["rule"], "separator");
    assert_eq!(res[3]["artist"], "Lena Muster");
    assert_eq!(res[3]["matched_alias"], "lm");

    // No artist found.
    assert_eq!(res[4]["rule"], "unorganized");
    assert!(res[4]["artist"].is_null());
    assert!(res[4]["group"].is_null());
    assert_eq!(
        res[4]["target_path"],
        "library/_Unsortiert/Irgendwas ohne Künstler.mp4"
    );
    // Dry run: nothing published.
    assert!(f.app.publisher.commands().is_empty());
}

#[tokio::test]
async fn sort_test_uses_stored_config_and_draft() {
    let f = fx().await;
    f.create("sorter", json!({ "library_root": "stored-root" }))
        .await;
    let names = json!(["Neue Band - Hit.mkv"]);

    // Stored configuration.
    let r = sort_test(&f, json!({ "names": names })).await;
    let b = check(&f.api, "testSortRules", &r, StatusCode::OK);
    assert_eq!(
        b["results"][0]["target_path"],
        "stored-root/mno/Neue Band/Hit.mp4"
    );

    // Draft wins over the stored one and is not saved.
    let r = sort_test(
        &f,
        json!({ "names": names, "config": { "library_root": "draft-root", "separators": [" ~ "] } }),
    )
    .await;
    let b = check(&f.api, "testSortRules", &r, StatusCode::OK);
    // " - " is no separator in the draft any more: no artist found, draft root applies.
    assert_eq!(b["results"][0]["rule"], "unorganized");
    assert_eq!(
        b["results"][0]["target_path"],
        "draft-root/_Unsortiert/Neue Band - Hit.mp4"
    );
    let g = f
        .req(Method::GET, "/api/v1/settings/sorter", None, None)
        .await;
    let g = check(&f.api, "getSettings", &g, StatusCode::OK);
    assert_eq!(g["value"], json!({ "library_root": "stored-root" }));
}

#[tokio::test]
async fn sort_test_without_stored_config_uses_defaults() {
    let f = fx_with(test_app_without_config_store()).await;
    let r = sort_test(&f, json!({ "names": ["Neue Band - Hit.mkv"] })).await;
    let b = check(&f.api, "testSortRules", &r, StatusCode::OK);
    assert_eq!(
        b["results"][0]["target_path"],
        "library/mno/Neue Band/Hit.mp4"
    );
}

#[tokio::test]
async fn sort_test_errors() {
    let f = fx().await;
    for body in [
        json!({ "names": [] }),
        json!({ "names": ["  "] }),
        json!({ "names": (0..201).map(|i| format!("n{i}.mp4")).collect::<Vec<_>>() }),
        json!({}),
        json!({ "names": ["a.mp4"], "bogus": 1 }),
    ] {
        let r = sort_test(&f, body).await;
        check(&f.api, "testSortRules", &r, StatusCode::BAD_REQUEST);
    }
    let r = sort_test(
        &f,
        json!({ "names": ["a - b.mp4"], "config": { "separators": 5 } }),
    )
    .await;
    let p = check(
        &f.api,
        "testSortRules",
        &r,
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    assert!(!p["errors"].as_array().unwrap().is_empty());
}
