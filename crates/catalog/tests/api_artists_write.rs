//! Künstler-Schreib-Endpunkte (Issue #99): je Endpunkt genau ein schema-valides Event, sofortige
//! Projektion, Fehlerfälle und Idempotenz. NATS wird durch den Mock-Publisher ersetzt.

mod support;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use support::*;
use vp_catalog::api::commands::UnavailableCommandPublisher;
use vp_catalog::db::artists;
use vp_catalog::naming::Naming;
use vp_catalog::projection::{self, Outcome};
use vp_common::naming::MatchConfig;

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
    async fn req(&self, m: Method, uri: &str, body: Option<Value>) -> Resp {
        send(&self.app.router, m, uri, Some(&self.cookie), body).await
    }

    async fn req_key(&self, m: Method, uri: &str, key: &str, body: Value) -> Resp {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req = axum::http::Request::builder()
            .method(m)
            .uri(uri)
            .header("cookie", &self.cookie)
            .header("idempotency-key", key)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.router.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        Resp {
            status: parts.status,
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes().to_vec(),
        }
    }

    async fn create(&self, name: &str) -> Value {
        let r = self
            .req(
                Method::POST,
                "/api/v1/artists",
                Some(json!({ "name": name })),
            )
            .await;
        let b = check(&self.api, "createArtist", &r, StatusCode::CREATED);
        self.app.publisher.sent.lock().unwrap().clear();
        b
    }

    /// Genau ein veröffentlichtes Event; prüft es gegen die Schemas.
    fn one_event(&self, subject: &str) -> vp_common::generated::Envelope {
        let sent = self.app.publisher.commands();
        assert_eq!(sent.len(), 1, "expected exactly one event: {sent:?}");
        assert_eq!(sent[0].0, subject);
        assert_valid_event(&sent[0].2);
        sent[0].2.clone()
    }

    fn none_sent(&self) {
        assert!(self.app.publisher.commands().is_empty());
    }
}

fn id(a: &Value) -> i64 {
    a["id"].as_i64().unwrap()
}

// ───────────────────────────── POST /artists ─────────────────────────────

#[tokio::test]
async fn create_publishes_one_event_and_projects() {
    let f = fx().await;
    let r = f
        .req(
            Method::POST,
            "/api/v1/artists",
            Some(json!({ "name": "  Lena Müller ", "aliases": ["L. Müller", "L. Müller"] })),
        )
        .await;
    let a = check(&f.api, "createArtist", &r, StatusCode::CREATED);
    let env = f.one_event("vp.artist.added");
    assert_eq!(env.data["name"], "Lena Müller");
    assert_eq!(env.data["source"], "manual");
    assert_eq!(env.data["aliases"], json!(["L. Müller"]));
    assert_eq!(a["name"], "Lena Müller");
    assert_eq!(a["source"], "manual");
    assert_eq!(a["match_key"], env.data["match_key"]);
    assert_eq!(a["aliases"].as_array().unwrap().len(), 1);
    assert_eq!(a["video_count"], 0);
    assert_eq!(
        r.header("location"),
        Some(format!("/api/v1/artists/{}", id(&a)).as_str())
    );
    // GET shows the same state.
    let g = f
        .req(Method::GET, &format!("/api/v1/artists/{}", id(&a)), None)
        .await;
    assert_eq!(check(&f.api, "getArtist", &g, StatusCode::OK), a);
    // Late delivery through the consumer changes nothing.
    let naming = Naming::default();
    let out = f
        .app
        .writer
        .transaction(move |tx| Ok(projection::apply(tx, &env, &naming).unwrap()))
        .await
        .unwrap();
    assert_eq!(out, Outcome::Duplicate);
}

#[tokio::test]
async fn create_errors() {
    let f = fx().await;
    for body in [
        json!({ "name": "" }),
        json!({ "name": "   " }),
        json!({ "name": "A/B" }),
        json!({ "name": "x", "aliases": [""] }),
        json!({ "name": "x", "bogus": 1 }),
        json!({}),
    ] {
        let r = f
            .req(Method::POST, "/api/v1/artists", Some(body.clone()))
            .await;
        check(&f.api, "createArtist", &r, StatusCode::BAD_REQUEST);
    }
    let r = send(
        &f.app.router,
        Method::POST,
        "/api/v1/artists",
        None,
        Some(json!({ "name": "x" })),
    )
    .await;
    check(&f.api, "createArtist", &r, StatusCode::UNAUTHORIZED);
    f.none_sent();
}

#[tokio::test]
async fn create_conflicts_on_name_and_alias() {
    let f = fx().await;
    let a = f.create("Alice").await;
    // Same match key (case-insensitive).
    let r = f
        .req(
            Method::POST,
            "/api/v1/artists",
            Some(json!({ "name": "ALICE" })),
        )
        .await;
    check(&f.api, "createArtist", &r, StatusCode::CONFLICT);
    // Alias key owned by another artist.
    let r = f
        .req(
            Method::POST,
            "/api/v1/artists",
            Some(json!({ "name": "Bob", "aliases": ["alice"] })),
        )
        .await;
    check(&f.api, "createArtist", &r, StatusCode::CONFLICT);
    f.none_sent();
    assert_eq!(id(&a), 1);
}

#[tokio::test]
async fn create_503_without_nats() {
    let app = test_app_with_commands(Arc::new(UnavailableCommandPublisher::default()));
    let cookie = login(&app.router).await;
    let api = OpenApi::load();
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/artists",
        Some(&cookie),
        Some(json!({ "name": "Alice" })),
    )
    .await;
    check(&api, "createArtist", &r, StatusCode::SERVICE_UNAVAILABLE);
    let list = get(&app.router, "/api/v1/artists", Some(&cookie)).await;
    assert_eq!(list.json()["total"], 0, "nothing projected without publish");
}

#[tokio::test]
async fn create_idempotent_key_publishes_once() {
    let f = fx().await;
    let body = json!({ "name": "Alice" });
    let r1 = f
        .req_key(Method::POST, "/api/v1/artists", "k1", body.clone())
        .await;
    let a1 = check(&f.api, "createArtist", &r1, StatusCode::CREATED);
    let r2 = f.req_key(Method::POST, "/api/v1/artists", "k1", body).await;
    let a2 = check(&f.api, "createArtist", &r2, StatusCode::CREATED);
    assert_eq!(a1, a2);
    assert_eq!(r2.header("location"), r1.header("location"));
    f.one_event("vp.artist.added");
}

#[tokio::test]
async fn match_key_follows_configured_naming() {
    let f = fx().await;
    f.app.naming.set(Naming {
        matching: MatchConfig {
            case_insensitive: false,
            ignore_accents: false,
            word_boundary: false,
        },
        ..Naming::default()
    });
    let a = f.create("Alice").await;
    assert_eq!(a["match_key"], "Alice", "case kept under this config");
    // With case-sensitive keys "ALICE" is a different artist.
    let r = f
        .req(
            Method::POST,
            "/api/v1/artists",
            Some(json!({ "name": "ALICE" })),
        )
        .await;
    let b = check(&f.api, "createArtist", &r, StatusCode::CREATED);
    assert_eq!(b["match_key"], "ALICE");
    f.one_event("vp.artist.added");
}

// ───────────────────────────── PATCH /artists/{id} ─────────────────────────────

#[tokio::test]
async fn rename_publishes_one_event_and_keeps_alias() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let r = f
        .req(
            Method::PATCH,
            &format!("/api/v1/artists/{}", id(&a)),
            Some(json!({ "name": "Alicia" })),
        )
        .await;
    let b = check(&f.api, "renameArtist", &r, StatusCode::OK);
    let env = f.one_event("vp.artist.renamed");
    assert_eq!(env.data["old_name"], "Alice");
    assert_eq!(env.data["new_name"], "Alicia");
    assert_eq!(env.data["match_key"], "alicia");
    assert_eq!(b["name"], "Alicia");
    assert_eq!(b["match_key"], "alicia");
    assert_eq!(
        b["aliases"][0]["alias_key"], "alice",
        "old key stays an alias"
    );
    assert_eq!(env.data["keep_old_name_as_alias"], true);
}

#[tokio::test]
async fn rename_without_alias_drops_old_name() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let r = f
        .req(
            Method::PATCH,
            &format!("/api/v1/artists/{}", id(&a)),
            Some(json!({ "name": "Alicia", "keep_old_name_as_alias": false })),
        )
        .await;
    let b = check(&f.api, "renameArtist", &r, StatusCode::OK);
    let env = f.one_event("vp.artist.renamed");
    assert_eq!(env.data["keep_old_name_as_alias"], false);
    assert_eq!(b["name"], "Alicia");
    assert_eq!(b["aliases"], json!([]), "old key is not kept");
}

#[tokio::test]
async fn rename_same_name_is_noop() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let r = f
        .req(
            Method::PATCH,
            &format!("/api/v1/artists/{}", id(&a)),
            Some(json!({ "name": "Alice" })),
        )
        .await;
    assert_eq!(check(&f.api, "renameArtist", &r, StatusCode::OK), a);
    f.none_sent();
}

#[tokio::test]
async fn rename_errors() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let b = f.create("Bob").await;
    let uri = format!("/api/v1/artists/{}", id(&a));
    for (u, body) in [
        (uri.clone(), json!({ "name": "" })),
        (uri.clone(), json!({})),
        ("/api/v1/artists/abc".to_owned(), json!({ "name": "X" })),
    ] {
        let r = f.req(Method::PATCH, &u, Some(body)).await;
        check(&f.api, "renameArtist", &r, StatusCode::BAD_REQUEST);
    }
    let r = f
        .req(
            Method::PATCH,
            "/api/v1/artists/999",
            Some(json!({ "name": "X" })),
        )
        .await;
    check(&f.api, "renameArtist", &r, StatusCode::NOT_FOUND);
    let r = f
        .req(Method::PATCH, &uri, Some(json!({ "name": "bob" })))
        .await;
    check(&f.api, "renameArtist", &r, StatusCode::CONFLICT);
    let r = send(
        &f.app.router,
        Method::PATCH,
        &uri,
        None,
        Some(json!({ "name": "X" })),
    )
    .await;
    check(&f.api, "renameArtist", &r, StatusCode::UNAUTHORIZED);
    f.none_sent();
    assert_eq!(id(&b), 2);
}

#[tokio::test]
async fn rename_503_without_nats() {
    let app = test_app_with_commands(Arc::new(UnavailableCommandPublisher::default()));
    let cookie = login(&app.router).await;
    let api = OpenApi::load();
    app.writer
        .call(|conn| {
            artists::insert(
                conn,
                &artists::NewArtist {
                    name: "Alice".into(),
                    match_key: "alice".into(),
                    source: "manual".into(),
                    created_at: "2026-01-01T00:00:00.000Z".into(),
                },
            )
        })
        .await
        .unwrap();
    let r = send(
        &app.router,
        Method::PATCH,
        "/api/v1/artists/1",
        Some(&cookie),
        Some(json!({ "name": "Alicia" })),
    )
    .await;
    check(&api, "renameArtist", &r, StatusCode::SERVICE_UNAVAILABLE);
    let g = get(&app.router, "/api/v1/artists/1", Some(&cookie)).await;
    assert_eq!(g.json()["name"], "Alice");
}

#[tokio::test]
async fn rename_idempotent_key_publishes_once() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let uri = format!("/api/v1/artists/{}", id(&a));
    let body = json!({ "name": "Alicia" });
    let r1 = f.req_key(Method::PATCH, &uri, "k", body.clone()).await;
    let r2 = f.req_key(Method::PATCH, &uri, "k", body).await;
    let b1 = check(&f.api, "renameArtist", &r1, StatusCode::OK);
    assert_eq!(b1, check(&f.api, "renameArtist", &r2, StatusCode::OK));
    f.one_event("vp.artist.renamed");
}

// ───────────────────────────── POST /artists/{id}/merge ─────────────────────────────

#[tokio::test]
async fn merge_publishes_one_event_and_projects() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let b = f.create("Bob").await;
    let r = f
        .req(
            Method::POST,
            &format!("/api/v1/artists/{}/merge", id(&a)),
            Some(json!({ "into_artist_id": id(&b) })),
        )
        .await;
    let t = check(&f.api, "mergeArtist", &r, StatusCode::OK);
    let env = f.one_event("vp.artist.merged");
    assert_eq!(env.data["source_names"], json!(["Alice"]));
    assert_eq!(env.data["target_name"], "Bob");
    assert_eq!(t["id"], b["id"]);
    assert_eq!(t["aliases"][0]["alias_key"], "alice");
    let g = f
        .req(Method::GET, &format!("/api/v1/artists/{}", id(&a)), None)
        .await;
    check(&f.api, "getArtist", &g, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn merge_errors() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let b = f.create("Bob").await;
    let uri = format!("/api/v1/artists/{}/merge", id(&a));
    for (u, body) in [
        (uri.clone(), json!({ "into_artist_id": id(&a) })),
        (uri.clone(), json!({ "into_artist_id": 0 })),
        (uri.clone(), json!({})),
        (
            "/api/v1/artists/abc/merge".to_owned(),
            json!({ "into_artist_id": id(&b) }),
        ),
    ] {
        let r = f.req(Method::POST, &u, Some(body)).await;
        check(&f.api, "mergeArtist", &r, StatusCode::BAD_REQUEST);
    }
    for (u, into) in [
        (uri.clone(), 999),
        ("/api/v1/artists/999/merge".to_owned(), id(&b)),
    ] {
        let r = f
            .req(Method::POST, &u, Some(json!({ "into_artist_id": into })))
            .await;
        check(&f.api, "mergeArtist", &r, StatusCode::NOT_FOUND);
    }
    let r = send(
        &f.app.router,
        Method::POST,
        &uri,
        None,
        Some(json!({ "into_artist_id": id(&b) })),
    )
    .await;
    check(&f.api, "mergeArtist", &r, StatusCode::UNAUTHORIZED);
    f.none_sent();
}

#[tokio::test]
async fn merge_503_without_nats() {
    let app = test_app_with_commands(Arc::new(UnavailableCommandPublisher::default()));
    let cookie = login(&app.router).await;
    let api = OpenApi::load();
    for n in ["Alice", "Bob"] {
        app.writer
            .call(move |conn| {
                artists::insert(
                    conn,
                    &artists::NewArtist {
                        name: n.into(),
                        match_key: n.to_lowercase(),
                        source: "manual".into(),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                    },
                )
            })
            .await
            .unwrap();
    }
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/artists/1/merge",
        Some(&cookie),
        Some(json!({ "into_artist_id": 2 })),
    )
    .await;
    check(&api, "mergeArtist", &r, StatusCode::SERVICE_UNAVAILABLE);
    let g = get(&app.router, "/api/v1/artists/1", Some(&cookie)).await;
    assert_eq!(g.status, StatusCode::OK, "source still exists");
}

// ───────────────────────────── DELETE /artists/{id} ─────────────────────────────

async fn seed_unavailable(names: &[&str]) -> (TestApp, String) {
    let app = test_app_with_commands(Arc::new(UnavailableCommandPublisher::default()));
    let cookie = login(&app.router).await;
    for n in names.iter().map(|n| n.to_string()) {
        app.writer
            .call(move |conn| {
                artists::insert(
                    conn,
                    &artists::NewArtist {
                        match_key: n.to_lowercase(),
                        name: n,
                        source: "manual".into(),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                    },
                )
            })
            .await
            .unwrap();
    }
    (app, cookie)
}

fn add_video(conn: &rusqlite::Connection) -> i64 {
    use vp_catalog::db::videos::{self, NewVideo, VideoStatus};
    videos::insert(
        conn,
        &NewVideo {
            correlation_id: "c1".into(),
            original_name: "a.mkv".into(),
            origin: "manual".into(),
            origin_ref: None,
            status: VideoStatus::Stored,
            sha256_original: "a".repeat(64),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        },
    )
    .unwrap()
}

async fn assign_video(f: &Fx, artist_id: i64) {
    f.app
        .writer
        .call(move |conn| {
            let v = add_video(conn);
            vp_catalog::db::sort_info::upsert(
                conn,
                &vp_catalog::db::sort_info::SortInfo {
                    video_id: v,
                    artist_id: Some(artist_id),
                    title: "t".into(),
                    rule: "manual".into(),
                    suggested_artist_id: None,
                },
            )
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn delete_publishes_one_event_and_projects() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let uri = format!("/api/v1/artists/{}", id(&a));
    let r = f.req(Method::DELETE, &uri, None).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert!(r.body.is_empty());
    let env = f.one_event("vp.artist.removed");
    assert_eq!(env.data["name"], "Alice");
    assert_eq!(env.data["match_key"], "alice");
    let g = f.req(Method::GET, &uri, None).await;
    check(&f.api, "getArtist", &g, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_errors() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let uri = format!("/api/v1/artists/{}", id(&a));
    let r = f.req(Method::DELETE, "/api/v1/artists/abc", None).await;
    check(&f.api, "deleteArtist", &r, StatusCode::BAD_REQUEST);
    let r = f.req(Method::DELETE, "/api/v1/artists/999", None).await;
    check(&f.api, "deleteArtist", &r, StatusCode::NOT_FOUND);
    let r = send(&f.app.router, Method::DELETE, &uri, None, None).await;
    check(&f.api, "deleteArtist", &r, StatusCode::UNAUTHORIZED);
    f.none_sent();
}

#[tokio::test]
async fn delete_with_videos_conflicts() {
    let f = fx().await;
    let a = f.create("Alice").await;
    assign_video(&f, id(&a)).await;
    let uri = format!("/api/v1/artists/{}", id(&a));
    let r = f.req(Method::DELETE, &uri, None).await;
    check(&f.api, "deleteArtist", &r, StatusCode::CONFLICT);
    f.none_sent();
    let g = f.req(Method::GET, &uri, None).await;
    check(&f.api, "getArtist", &g, StatusCode::OK);
}

#[tokio::test]
async fn delete_artist_that_is_only_suggested() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let aid = id(&a);
    f.app
        .writer
        .call(move |conn| {
            let v = add_video(conn);
            vp_catalog::db::sort_info::upsert(
                conn,
                &vp_catalog::db::sort_info::SortInfo {
                    video_id: v,
                    artist_id: None,
                    title: "t".into(),
                    rule: "unorganized".into(),
                    suggested_artist_id: Some(aid),
                },
            )
        })
        .await
        .unwrap();
    let r = f
        .req(Method::DELETE, &format!("/api/v1/artists/{aid}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    f.one_event("vp.artist.removed");
}

#[tokio::test]
async fn delete_503_without_nats() {
    let (app, cookie) = seed_unavailable(&["Alice"]).await;
    let api = OpenApi::load();
    let r = send(
        &app.router,
        Method::DELETE,
        "/api/v1/artists/1",
        Some(&cookie),
        None,
    )
    .await;
    check(&api, "deleteArtist", &r, StatusCode::SERVICE_UNAVAILABLE);
    let g = get(&app.router, "/api/v1/artists/1", Some(&cookie)).await;
    assert_eq!(g.status, StatusCode::OK, "artist still exists");
}

#[tokio::test]
async fn delete_idempotent_key_publishes_once() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let uri = format!("/api/v1/artists/{}", id(&a));
    for _ in 0..2 {
        let r = f.req_key(Method::DELETE, &uri, "k", json!({})).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    }
    f.one_event("vp.artist.removed");
}

// ───────────────────────────── POST /artists/{id}/aliases ─────────────────────────────

#[tokio::test]
async fn alias_add_publishes_one_event_and_projects() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let uri = format!("/api/v1/artists/{}/aliases", id(&a));
    let r = f
        .req(Method::POST, &uri, Some(json!({ "alias": " Ali  " })))
        .await;
    let b = check(&f.api, "addArtistAlias", &r, StatusCode::CREATED);
    let env = f.one_event("vp.artist.alias_added");
    assert_eq!(env.data["artist_name"], "Alice");
    assert_eq!(env.data["alias"], "Ali");
    assert_eq!(env.data["alias_key"], "ali");
    assert_eq!(b["aliases"][0]["alias_key"], "ali");
}

#[tokio::test]
async fn alias_add_existing_own_alias_is_noop() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let uri = format!("/api/v1/artists/{}/aliases", id(&a));
    let body = json!({ "alias": "Ali" });
    let r = f.req(Method::POST, &uri, Some(body.clone())).await;
    let first = check(&f.api, "addArtistAlias", &r, StatusCode::CREATED);
    f.app.publisher.sent.lock().unwrap().clear();
    let r = f.req(Method::POST, &uri, Some(body)).await;
    let again = check(&f.api, "addArtistAlias", &r, StatusCode::CREATED);
    assert_eq!(first, again);
    f.none_sent();
}

#[tokio::test]
async fn alias_add_errors() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let uri = format!("/api/v1/artists/{}/aliases", id(&a));
    for body in [
        json!({ "alias": "  " }),
        json!({ "alias": "a/b" }),
        json!({}),
    ] {
        let r = f.req(Method::POST, &uri, Some(body)).await;
        check(&f.api, "addArtistAlias", &r, StatusCode::BAD_REQUEST);
    }
    let r = f
        .req(
            Method::POST,
            "/api/v1/artists/abc/aliases",
            Some(json!({ "alias": "x" })),
        )
        .await;
    check(&f.api, "addArtistAlias", &r, StatusCode::BAD_REQUEST);
    let r = f
        .req(
            Method::POST,
            "/api/v1/artists/999/aliases",
            Some(json!({ "alias": "x" })),
        )
        .await;
    check(&f.api, "addArtistAlias", &r, StatusCode::NOT_FOUND);
    let r = send(
        &f.app.router,
        Method::POST,
        &uri,
        None,
        Some(json!({ "alias": "x" })),
    )
    .await;
    check(&f.api, "addArtistAlias", &r, StatusCode::UNAUTHORIZED);
    f.none_sent();
}

#[tokio::test]
async fn alias_add_conflicts() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let b = f.create("Bob").await;
    let uri_a = format!("/api/v1/artists/{}/aliases", id(&a));
    let uri_b = format!("/api/v1/artists/{}/aliases", id(&b));
    // Bob owns the alias "Bobby".
    let r = f
        .req(Method::POST, &uri_b, Some(json!({ "alias": "Bobby" })))
        .await;
    check(&f.api, "addArtistAlias", &r, StatusCode::CREATED);
    f.app.publisher.sent.lock().unwrap().clear();
    for alias in ["bob", "BOBBY", "alice"] {
        let r = f
            .req(Method::POST, &uri_a, Some(json!({ "alias": alias })))
            .await;
        check(&f.api, "addArtistAlias", &r, StatusCode::CONFLICT);
    }
    f.none_sent();
}

#[tokio::test]
async fn alias_add_503_without_nats() {
    let (app, cookie) = seed_unavailable(&["Alice"]).await;
    let api = OpenApi::load();
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/artists/1/aliases",
        Some(&cookie),
        Some(json!({ "alias": "Ali" })),
    )
    .await;
    check(&api, "addArtistAlias", &r, StatusCode::SERVICE_UNAVAILABLE);
}

// ───────────────────────────── DELETE /artists/{id}/aliases/{alias} ─────────────────────────────

#[tokio::test]
async fn alias_remove_by_display_form_and_key() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let base = format!("/api/v1/artists/{}/aliases", id(&a));
    for alias in ["Ali Baba", "Lissy"] {
        let r = f
            .req(Method::POST, &base, Some(json!({ "alias": alias })))
            .await;
        check(&f.api, "addArtistAlias", &r, StatusCode::CREATED);
    }
    f.app.publisher.sent.lock().unwrap().clear();

    let r = f
        .req(Method::DELETE, &format!("{base}/Ali%20Baba"), None)
        .await;
    let b = check(&f.api, "removeArtistAlias", &r, StatusCode::OK);
    let env = f.one_event("vp.artist.alias_removed");
    assert_eq!(env.data["alias_key"], "ali baba");
    assert_eq!(env.data["alias"], "Ali Baba");
    assert_eq!(b["aliases"].as_array().unwrap().len(), 1);
    f.app.publisher.sent.lock().unwrap().clear();

    let r = f.req(Method::DELETE, &format!("{base}/lissy"), None).await;
    let b = check(&f.api, "removeArtistAlias", &r, StatusCode::OK);
    f.one_event("vp.artist.alias_removed");
    assert!(b["aliases"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn alias_remove_errors() {
    let f = fx().await;
    let a = f.create("Alice").await;
    let b = f.create("Bob").await;
    let r = f
        .req(
            Method::POST,
            &format!("/api/v1/artists/{}/aliases", id(&b)),
            Some(json!({ "alias": "Bobby" })),
        )
        .await;
    check(&f.api, "addArtistAlias", &r, StatusCode::CREATED);
    f.app.publisher.sent.lock().unwrap().clear();
    let base = format!("/api/v1/artists/{}/aliases", id(&a));
    // unknown alias, alias of another artist
    for alias in ["nope", "Bobby"] {
        let r = f
            .req(Method::DELETE, &format!("{base}/{alias}"), None)
            .await;
        check(&f.api, "removeArtistAlias", &r, StatusCode::NOT_FOUND);
    }
    let r = f
        .req(Method::DELETE, "/api/v1/artists/999/aliases/x", None)
        .await;
    check(&f.api, "removeArtistAlias", &r, StatusCode::NOT_FOUND);
    let r = f
        .req(Method::DELETE, "/api/v1/artists/abc/aliases/x", None)
        .await;
    check(&f.api, "removeArtistAlias", &r, StatusCode::BAD_REQUEST);
    let r = send(
        &f.app.router,
        Method::DELETE,
        &format!("{base}/x"),
        None,
        None,
    )
    .await;
    check(&f.api, "removeArtistAlias", &r, StatusCode::UNAUTHORIZED);
    f.none_sent();
}

#[tokio::test]
async fn alias_remove_503_without_nats() {
    let (app, cookie) = seed_unavailable(&["Alice"]).await;
    let api = OpenApi::load();
    app.writer
        .call(|conn| artists::add_alias(conn, "ali", 1))
        .await
        .unwrap();
    let r = send(
        &app.router,
        Method::DELETE,
        "/api/v1/artists/1/aliases/ali",
        Some(&cookie),
        None,
    )
    .await;
    check(
        &api,
        "removeArtistAlias",
        &r,
        StatusCode::SERVICE_UNAVAILABLE,
    );
    let g = get(&app.router, "/api/v1/artists/1", Some(&cookie)).await;
    assert_eq!(g.json()["aliases"].as_array().unwrap().len(), 1);
}
