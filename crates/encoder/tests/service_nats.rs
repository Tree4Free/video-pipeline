//! Ende-zu-Ende: echtes Encoder-Binary gegen `nats-server` mit Temp-`/data` und echtem ffmpeg (#107).
//! Wird ohne `nats-server` oder `ffmpeg` übersprungen.
#![cfg(unix)]

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use vp_common::generated::EncodeRequestedV1;
use vp_common::nats::{EventContext, Publisher, Source};

const ID: &str = "01HZX3K4M5N6P7Q8R9S0T1V2W3";
// Im Default-Profilsatz enthalten und nur von ffmpeg/libsvtav1 abhängig.
const PROFILE: &str = "av1-svt-mainline";

fn spawn(url: &str, storage: &std::path::Path, workdir: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_vp-encoder"))
        .env("VP_NATS_URL", url)
        .env("VP_INSTANCE", "e2e")
        .env("VP_STORAGE_ROOT", storage)
        .env("VP_WORKDIR", workdir)
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

fn stop(mut child: Child) {
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();
}

fn make_video(path: &std::path::Path) -> bool {
    Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=d=3:s=160x120:r=10",
        ])
        .args(["-f", "lavfi", "-i", "sine=d=3", "-pix_fmt", "yuv420p", "-y"])
        .arg(path)
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test]
async fn encodes_job_into_staging_and_emits_events() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let orig_dir = dir.path().join("work").join(ID);
    std::fs::create_dir_all(&orig_dir).unwrap();
    if !make_video(&orig_dir.join("original.mp4")) {
        eprintln!("ffmpeg nicht verfügbar – Test übersprungen");
        return;
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.>").await.unwrap();
    let child = spawn(&server.url(), dir.path(), work.path());

    let publisher = Publisher::new(client.clone(), Source::new("analyzer", "e2e").unwrap());
    let req: EncodeRequestedV1 = serde_json::from_value(json!({
        "video_id": ID,
        "path": format!("work/{ID}/original.mp4"),
        "original_name": "original.mp4",
        "profile": PROFILE,
    }))
    .unwrap();

    let mut types = Vec::new();
    let mut published = false;
    let result = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            let ty = env["type"].as_str().unwrap_or_default().to_owned();
            if ty == "service.heartbeat" && !published {
                publisher
                    .publish_to(PROFILE, &req, &EventContext::origin())
                    .await
                    .unwrap();
                published = true;
            }
            if ty.starts_with("encode.") && ty != "encode.requested" || ty.starts_with("verify.") {
                types.push(ty.clone());
            }
            if ty == "verify.completed" || ty == "video.rejected" {
                break;
            }
        }
    })
    .await;
    stop(child);
    result.expect("Events innerhalb von 120 s");

    assert!(types.contains(&"encode.started".to_string()), "{types:?}");
    assert!(types.contains(&"encode.completed".to_string()), "{types:?}");
    assert_eq!(types.last().map(String::as_str), Some("verify.completed"));
    let staged = dir.path().join("staging").join(ID);
    assert!(
        staged.join("out.mp4").is_file(),
        "staging/{ID}/out.mp4 fehlt"
    );
    assert!(!staged.join("out.mp4.part").exists());
}

#[tokio::test]
async fn unreachable_storage_reports_degraded() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let storage = dir.path().join("data");
    std::fs::create_dir(&storage).unwrap();

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.service.heartbeat").await.unwrap();
    let child = spawn(&server.url(), &storage, work.path());

    let mut removed = false;
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            if !removed {
                std::fs::remove_dir_all(&storage).unwrap();
                removed = true;
                continue;
            }
            if env["payload"]["status"] == "degraded" {
                break;
            }
        }
    })
    .await;
    stop(child);
    result.expect("Heartbeat `degraded` innerhalb von 60 s");
}
