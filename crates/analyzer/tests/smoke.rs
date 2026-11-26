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
    service_smoke::starts_sends_heartbeat_and_stops(
        &server,
        env!("CARGO_BIN_EXE_vp-analyzer"),
        "analyzer",
        &[],
    )
    .await;
}
