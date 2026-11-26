//! Prozess-Test für Service-Binaries: starten, Heartbeat empfangen, per SIGTERM beenden.
//!
//! Wird per `#[path]` in die Smoke-Tests der Service-Crates eingebunden (`CARGO_BIN_EXE_*`
//! gibt es nur im eigenen Paket).

#![allow(dead_code)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use futures::StreamExt;

use super::nats_server::NatsServer;

/// Startet `bin` gegen `server`, wartet auf einen Heartbeat von `service` und sendet SIGTERM.
/// Erwartet Exit-Code 0 und einen letzten Heartbeat mit `stopping`.
#[cfg(unix)]
pub async fn starts_sends_heartbeat_and_stops(
    server: &NatsServer,
    bin: &str,
    service: &str,
    envs: &[(&str, String)],
) {
    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.service.heartbeat").await.unwrap();
    async_nats::jetstream::new(client.clone())
        .query_account()
        .await
        .unwrap();

    let mut cmd = Command::new(bin);
    cmd.env("VP_NATS_URL", server.url())
        .env("VP_INSTANCE", "smoke")
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("Binary starten");

    let wait = async {
        loop {
            let msg = sub.next().await.expect("Abonnement beendet");
            let env: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
            if env["data"]["service"] == service && env["data"]["status"] == "running" {
                return env;
            }
        }
    };
    let env = tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("kein Heartbeat empfangen");
    assert_eq!(env["data"]["instance"], format!("{service}@smoke"));

    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = Instant::now() + Duration::from_secs(15);
    let exit = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("Prozess beendet sich nicht nach SIGTERM");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(exit.code(), Some(0), "Exit-Code nach SIGTERM");

    let last = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = sub.next().await.expect("Abonnement beendet");
            let env: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
            if env["data"]["status"] == "stopping" {
                return;
            }
        }
    })
    .await;
    assert!(last.is_ok(), "kein Heartbeat mit stopping");
}
