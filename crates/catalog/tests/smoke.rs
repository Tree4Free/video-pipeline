//! Prozess-Test: Binary startet, sendet Heartbeats und endet nach SIGTERM mit Exit-Code 0 (#84).
#![cfg(unix)]

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;
#[path = "../../common/tests/support/service_smoke.rs"]
mod service_smoke;

#[tokio::test]
async fn starts_sends_heartbeat_and_stops() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let hash = vp_catalog::server::hash_password("test").unwrap();
    service_smoke::starts_sends_heartbeat_and_stops(
        &server,
        env!("CARGO_BIN_EXE_vp-catalog"),
        "catalog",
        &[
            ("VP_CATALOG_BIND", "127.0.0.1:0".into()),
            (
                "VP_CATALOG_DB",
                dir.path().join("catalog.db").display().to_string(),
            ),
            ("VP_CATALOG_WEB_DIR", dir.path().display().to_string()),
            ("VP_CATALOG_PASSWORD_HASH", hash),
        ],
    )
    .await;
}
