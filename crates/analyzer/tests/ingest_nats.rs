//! Ende-zu-Ende: echtes Analyzer-Binary gegen `nats-server` mit Temp-`/data` (#20).
//! Wird ohne `nats-server` oder `ffmpeg` übersprungen.
#![cfg(unix)]

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use futures::StreamExt;
use vp_common::generated::FileAvailableV1;
use vp_common::nats::{EventContext, Publisher, Source};

/// Kills the spawned analyzer on every exit path, including a panicking test.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    /// Graceful path: SIGTERM, then wait. `Drop` then has nothing left to kill.
    fn stop(mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn end_to_end_with_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    for d in ["inbox", "work", "rejected"] {
        std::fs::create_dir(dir.path().join(d)).unwrap();
    }
    let video = dir.path().join("inbox/test.mp4");
    let made = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=d=12:s=160x120:r=10",
        ])
        .args(["-pix_fmt", "yuv420p", "-y"])
        .arg(&video)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("ffmpeg nicht verfügbar – Test übersprungen");
        return;
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.>").await.unwrap();
    let publisher = Publisher::new(client.clone(), Source::new("download", "e2e").unwrap());
    let payload: FileAvailableV1 = serde_json::from_value(serde_json::json!({
        "path": "inbox/test.mp4", "origin": "download"
    }))
    .unwrap();
    let guard = ChildGuard(Some(
        Command::new(env!("CARGO_BIN_EXE_vp-analyzer"))
            .env("VP_NATS_URL", server.url())
            .env("VP_INSTANCE", "e2e")
            .env("VP_STORAGE_ROOT", dir.path())
            .env("VP_HEARTBEAT_INTERVAL_S", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ));

    let mut seen = Vec::new();
    let mut published = false;
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(msg) = sub.next().await {
            let env: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            let ty = env["type"].as_str().unwrap_or_default().to_owned();
            if ty == "service.heartbeat" && !published {
                // Der Analyzer läuft (Streams und Consumer stehen): Datei melden.
                publisher
                    .publish(&payload, &EventContext::origin())
                    .await
                    .unwrap();
                published = true;
            }
            if matches!(
                ty.as_str(),
                "video.ingested" | "video.probed" | "hash.requested"
            ) {
                seen.push(env);
                if seen.len() == 3 {
                    break;
                }
            }
        }
    })
    .await;
    guard.stop();
    result.expect("Events innerhalb von 60 s");

    let types: Vec<_> = seen.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["video.ingested", "video.probed", "hash.requested"]);
    assert_eq!(seen[1]["causation_id"], seen[0]["id"]);
    assert_eq!(seen[2]["causation_id"], seen[1]["id"]);
    assert_eq!(seen[0]["correlation_id"], seen[2]["correlation_id"]);
}
