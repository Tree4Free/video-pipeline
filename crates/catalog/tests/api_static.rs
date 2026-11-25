mod support;

use axum::http::StatusCode;
use support::*;

fn web_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>SPA</html>").unwrap();
    std::fs::create_dir_all(dir.path().join("_app/immutable")).unwrap();
    std::fs::write(dir.path().join("_app/immutable/app.js"), "console.log(1)").unwrap();
    std::fs::write(dir.path().join("favicon.svg"), "<svg/>").unwrap();
    dir
}

#[tokio::test]
async fn spa_fallback_serves_index() {
    let dir = web_dir();
    let app = test_app_with_web(Some(dir.path().to_owned()));
    for uri in ["/", "/videos/123", "/index.html"] {
        let r = get(&app.router, uri, None).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}");
        assert_eq!(r.text(), "<html>SPA</html>", "{uri}");
        assert_eq!(r.header("cache-control"), Some("no-cache"), "{uri}");
    }
}

#[tokio::test]
async fn serves_asset() {
    let dir = web_dir();
    let app = test_app_with_web(Some(dir.path().to_owned()));
    let r = get(&app.router, "/_app/immutable/app.js", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.text(), "console.log(1)");
    assert_eq!(
        r.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    let r = get(&app.router, "/favicon.svg", None).await;
    assert_eq!(r.text(), "<svg/>");
}

#[tokio::test]
async fn api_unknown_path_is_problem_404() {
    let dir = web_dir();
    let app = test_app_with_web(Some(dir.path().to_owned()));
    let c = login(&app.router).await;
    for uri in ["/api/v1/gibtsnicht", "/api/other"] {
        let r = get(&app.router, uri, Some(&c)).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(r.header("content-type"), Some("application/problem+json"));
        assert_eq!(r.json()["status"], 404);
    }
}

#[tokio::test]
async fn missing_web_dir_returns_503_for_ui() {
    let dir = tempfile::tempdir().unwrap();
    for web in [None, Some(dir.path().to_owned())] {
        let app = test_app_with_web(web);
        assert_eq!(
            get(&app.router, "/", None).await.status,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            get(&app.router, "/videos/1", None).await.status,
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Die API läuft trotzdem.
        assert_eq!(
            get(&app.router, "/api/v1/health", None).await.status,
            StatusCode::OK
        );
    }
}
