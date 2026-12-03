mod support;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::json;
use support::*;

#[tokio::test]
async fn login_sets_cookie_and_returns_session() {
    let app = test_app();
    let api = OpenApi::load();
    let r = post_login(&app.router, USER, PASSWORD).await;
    let body = check(&api, "login", &r, StatusCode::OK);
    assert_eq!(body["username"], USER);
    let cookie = r.header("set-cookie").unwrap();
    for attr in ["HttpOnly", "SameSite=Strict", "Path=/", "vp_session="] {
        assert!(cookie.contains(attr), "{attr} missing in {cookie}");
    }
    assert!(!cookie.contains("Secure"));

    let c = cookie_from(&r);
    let r = get(&app.router, "/api/v1/auth/session", Some(&c)).await;
    let body = check(&api, "getSession", &r, StatusCode::OK);
    assert_eq!(body["username"], USER);
}

#[tokio::test]
async fn wrong_password_and_wrong_user_are_401() {
    let app = test_app();
    let api = OpenApi::load();
    let a = post_login(&app.router, USER, "nope").await;
    let b = post_login(&app.router, "someone", PASSWORD).await;
    let a_body = check(&api, "login", &a, StatusCode::UNAUTHORIZED);
    let b_body = check(&api, "login", &b, StatusCode::UNAUTHORIZED);
    assert_eq!(a_body, b_body, "same answer for both failures");
    assert!(a.header("set-cookie").is_none());
}

#[tokio::test]
async fn malformed_login_is_400() {
    let app = test_app();
    let api = OpenApi::load();
    for body in [
        json!({}),
        json!({"username": "", "password": "x"}),
        json!({"username": "a", "password": "b", "x": 1}),
    ] {
        let r = send(
            &app.router,
            Method::POST,
            "/api/v1/auth/login",
            None,
            Some(body),
        )
        .await;
        check(&api, "login", &r, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn rate_limit_after_five_failures() {
    let app = test_app();
    let api = OpenApi::load();
    for _ in 0..5 {
        let r = post_login(&app.router, USER, "bad").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    // Auch das richtige Passwort wird nun abgewiesen.
    let r = post_login(&app.router, USER, PASSWORD).await;
    check(&api, "login", &r, StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=60).contains(&retry));
}

#[tokio::test]
async fn rate_limit_resets_after_window() {
    let app = test_app();
    for _ in 0..5 {
        post_login(&app.router, USER, "bad").await;
    }
    assert_eq!(
        post_login(&app.router, USER, PASSWORD).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    app.clock.advance(Duration::from_secs(61));
    assert_eq!(
        post_login(&app.router, USER, PASSWORD).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn successful_login_resets_failure_counter() {
    let app = test_app();
    for _ in 0..4 {
        post_login(&app.router, USER, "bad").await;
    }
    assert_eq!(
        post_login(&app.router, USER, PASSWORD).await.status,
        StatusCode::OK
    );
    for _ in 0..4 {
        assert_eq!(
            post_login(&app.router, USER, "bad").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn logout_invalidates_session() {
    let app = test_app();
    let api = OpenApi::load();
    let c = login(&app.router).await;
    let r = send(
        &app.router,
        Method::POST,
        "/api/v1/auth/logout",
        Some(&c),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.header("set-cookie").unwrap().contains("Max-Age=0"));
    let r = get(&app.router, "/api/v1/auth/session", Some(&c)).await;
    check(&api, "getSession", &r, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn expired_session_is_401_and_activity_extends_it() {
    let app = test_app();
    let api = OpenApi::load();
    let c = login(&app.router).await;
    // Gleitend: Zugriffe kurz vor Ablauf verlängern.
    for _ in 0..3 {
        app.clock.advance(TTL - Duration::from_secs(60));
        let r = get(&app.router, "/api/v1/auth/session", Some(&c)).await;
        assert_eq!(r.status, StatusCode::OK);
    }
    app.clock.advance(TTL + Duration::from_secs(1));
    let r = get(&app.router, "/api/v1/auth/session", Some(&c)).await;
    check(&api, "getSession", &r, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn health_needs_no_login() {
    let app = test_app();
    let api = OpenApi::load();
    let r = get(&app.router, "/api/v1/health", None).await;
    let body = check(&api, "getHealth", &r, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    let commit = body["commit"].as_str().expect("commit is a string");
    assert!(
        commit == "unknown"
            || commit
                .strip_suffix("-dirty")
                .unwrap_or(commit)
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "unexpected commit {commit}"
    );
}

#[tokio::test]
async fn all_protected_operations_require_session() {
    let app = test_app();
    let api = OpenApi::load();
    let mut checked = 0;
    for (method, path, op) in api.operations() {
        if op["security"].as_array().is_some_and(|s| s.is_empty()) {
            continue;
        }
        let mut uri = String::from("/api/v1");
        let mut rest = path.as_str();
        while let Some(start) = rest.find('{') {
            uri.push_str(&rest[..start]);
            let end = rest.find('}').unwrap();
            uri.push('1');
            rest = &rest[end + 1..];
        }
        uri.push_str(rest);
        let r = send(&app.router, method.parse().unwrap(), &uri, None, None).await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "{method} {uri} {}",
            r.text()
        );
        assert_eq!(r.header("content-type"), Some("application/problem+json"));
        api.validate_response(op["operationId"].as_str().unwrap(), 401, &r.json());
        checked += 1;
    }
    assert!(checked > 40, "only {checked} operations checked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limit_holds_under_concurrency() {
    let app = test_app();
    let mut tasks = Vec::new();
    for _ in 0..20 {
        let router = app.router.clone();
        tasks.push(tokio::spawn(async move {
            post_login(&router, USER, "bad").await.status
        }));
    }
    let mut unauthorized = 0;
    let mut limited = 0;
    for t in tasks {
        match t.await.unwrap() {
            StatusCode::UNAUTHORIZED => unauthorized += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            s => panic!("unexpected {s}"),
        }
    }
    assert_eq!(unauthorized, 5);
    assert_eq!(limited, 15);
}

#[tokio::test]
async fn login_requires_json_content_type() {
    let app = test_app();
    let r = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/login")
        .header("content-type", "text/plain")
        .body(axum::body::Body::from(
            json!({"username": USER, "password": PASSWORD}).to_string(),
        ))
        .unwrap();
    use tower::ServiceExt;
    let resp = app.router.clone().oneshot(r).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
