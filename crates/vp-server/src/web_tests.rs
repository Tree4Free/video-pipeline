//! Web UI through the full router: pages, forms and the cross-site check.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use crate::app::{self, tests::test_app};

async fn send(web: &Router, request: Request<Body>) -> (u16, String, Option<String>) {
    let response = web.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|l| l.to_str().unwrap().to_owned());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        String::from_utf8_lossy(&body).into_owned(),
        location,
    )
}

pub async fn get(web: &Router, uri: &str) -> (u16, String) {
    let (status, body, _) = send(web, Request::get(uri).body(Body::empty()).unwrap()).await;
    (status, body)
}

fn form(uri: &str) -> axum::http::request::Builder {
    Request::post(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::HOST, "nas:8080")
}

pub async fn post(web: &Router, uri: &str, body: &str) -> (u16, String) {
    let request = form(uri)
        .header(header::ORIGIN, "http://nas:8080")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let (status, body, location) = send(web, request).await;
    (status, location.unwrap_or(body))
}

#[tokio::test]
async fn artists_can_be_added_renamed_and_merged() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    let (status, location) = post(&web, "/artists", "name=Daft+Punk").await;
    assert_eq!(status, 303);
    assert!(location.starts_with("/artists/1?msg="), "{location}");
    post(&web, "/artists", "name=Daft+Pank").await;
    post(&web, "/artists/1/aliases", "alias=DP").await;
    let (_, body) = get(&web, "/artists?q=dp").await;
    assert!(
        body.contains("Daft Punk") && !body.contains("Daft Pank"),
        "{body}"
    );
    let (status, _) = post(&web, "/artists/2/merge", "into=1").await;
    assert_eq!(status, 303);
    let (_, body) = get(&web, "/artists/1").await;
    assert!(
        body.contains("Daft Pank"),
        "the old name becomes an alias: {body}"
    );
    post(&web, "/artists/1/rename", "name=Daft+Punk+%28FR%29").await;
    let (_, body) = get(&web, "/artists").await;
    assert!(body.contains("Daft Punk (FR)"), "{body}");
    let (status, _) = post(&web, "/artists/1/delete", "").await;
    assert_eq!(status, 303);
    let (status, _) = get(&web, "/artists/1").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn workers_show_their_token_once() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let (status, body) = post(
        &web,
        "/workers",
        "id=macbook&name=MacBook&weight=90&max_concurrent=2",
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("Copy it now"), "{body}");
    let (_, body) = get(&web, "/workers").await;
    assert!(body.contains("MacBook") && !body.contains("Copy it now"));
    let (status, _) = post(&web, "/workers/macbook", "enabled=false").await;
    assert_eq!(status, 303);
    let (status, _) = post(&web, "/workers/local", "weight=10&max_concurrent=3").await;
    assert_eq!(status, 303);
    let workers = app
        .db
        .call(|c| vp_catalog::hash_workers::list(c))
        .await
        .unwrap();
    assert_eq!((workers[0].id.as_str(), workers[0].weight), ("local", 10));
    assert!(!workers[1].enabled);
    let (status, _) = post(&web, "/workers", "id=bad%20id&weight=1&max_concurrent=1").await;
    assert_eq!(status, 400);
    post(&web, "/workers/macbook/remove", "").await;
    let (_, body) = get(&web, "/workers").await;
    assert!(!body.contains("/workers/macbook/"), "{body}");
}

#[tokio::test]
async fn settings_are_checked_before_saving() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let (status, _) = post(
        &web,
        "/settings/matcher",
        "json=%7B%22compact_ratio%22%3A0.5%7D",
    )
    .await;
    assert_eq!(status, 303);
    let saved = app
        .db
        .call(|c| vp_matcher::settings::load(c))
        .await
        .unwrap();
    assert_eq!(saved.compact_ratio, 0.5);
    let (status, _) = post(
        &web,
        "/settings/matcher",
        "json=%7B%22compact_ratio%22%3A%22x%22%7D",
    )
    .await;
    assert_eq!(status, 400);
    let (status, _) = post(&web, "/settings/nope", "json=%7B%7D").await;
    assert_eq!(status, 404);
    let (_, body) = get(&web, "/settings").await;
    assert!(body.contains("compact_ratio"));
}

#[tokio::test]
async fn cross_site_posts_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    for (origin, referer) in [
        (Some("http://evil.example"), None),
        (None, Some("http://evil.example/page")),
        (Some("null"), None),
    ] {
        let mut request = form("/trash/purge");
        if let Some(o) = origin {
            request = request.header(header::ORIGIN, o);
        }
        if let Some(r) = referer {
            request = request.header(header::REFERER, r);
        }
        let (status, _, _) = send(&web, request.body(Body::from("confirm=yes")).unwrap()).await;
        assert_eq!(status, 403, "{origin:?} {referer:?}");
    }
    // Same host, also behind a proxy that rewrites Host.
    let request = form("/trash/purge")
        .header(header::REFERER, "http://nas:8080/trash")
        .body(Body::from("confirm=yes"))
        .unwrap();
    assert_eq!(send(&web, request).await.0, 303);
    let request = Request::post("/trash/purge")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::HOST, "127.0.0.1:8080")
        .header("x-forwarded-host", "videos.home")
        .header(header::ORIGIN, "https://videos.home")
        .body(Body::from("confirm=yes"))
        .unwrap();
    assert_eq!(send(&web, request).await.0, 303);
    // The worker API is not affected.
    let (status, _) = get(&web, "/static/app.css").await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn purge_needs_a_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    let (status, location) = post(&web, "/trash/purge", "").await;
    assert_eq!(status, 303);
    assert!(location.contains("Nothing%20deleted"), "{location}");
}
