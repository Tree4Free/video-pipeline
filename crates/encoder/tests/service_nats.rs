//! Ende-zu-Ende: echtes Encoder-Binary gegen `nats-server` mit Temp-`/data` und echtem ffmpeg (#107).
//! Wird ohne `nats-server` übersprungen (außer `VP_REQUIRE_NATS_SERVER=1`) und ohne
//! `ffmpeg` (außer `VP_REQUIRE_FFMPEG=1`).
#![cfg(unix)]

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use vp_common::generated::EncodeRequestedV1;
use vp_common::nats::{EventContext, Publisher, Source};

const ID: &str = "01HZX3K4M5N6P7Q8R9S0T1V2W3";
// Im Default-Profilsatz enthalten und nur von ffmpeg/libsvtav1 abhängig.
const PROFILE: &str = "av1-svt-mainline";

/// Owns a spawned encoder; a panicking test must not leave a `vp-encoder` behind.
struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn(url: &str, storage: &std::path::Path, workdir: &std::path::Path) -> ChildGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_vp-encoder"))
        .env("VP_NATS_URL", url)
        .env("VP_INSTANCE", "e2e")
        .env("VP_STORAGE_ROOT", storage)
        .env("VP_WORKDIR", workdir)
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    ChildGuard(Some(child))
}

/// Graceful stop (SIGTERM) and wait; the guard's `Drop` only kills when this was not reached.
fn stop(mut guard: ChildGuard) {
    let Some(mut child) = guard.0.take() else {
        return;
    };
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();
}

fn make_video(path: &std::path::Path, duration_s: u32, size: &str) -> bool {
    Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=d={duration_s}:s={size}:r=25"))
        .arg("-f")
        .arg("lavfi")
        .arg("-i")
        .arg(format!("sine=d={duration_s}"))
        // mpeg4 at high quality: clearly larger than any AV1 result, so the size rule keeps it.
        .args([
            "-c:v", "mpeg4", "-q:v", "2", "-c:a", "aac", "-pix_fmt", "yuv420p", "-y",
        ])
        .arg(path)
        .status()
        .is_ok_and(|s| s.success())
}

/// Erzeugt das Testvideo; ohne ffmpeg `false` (übersprungen), mit `VP_REQUIRE_FFMPEG=1` Panik.
fn prepare_video(path: &std::path::Path, duration_s: u32, size: &str) -> bool {
    if make_video(path, duration_s, size) {
        return true;
    }
    assert!(
        std::env::var("VP_REQUIRE_FFMPEG").as_deref() != Ok("1"),
        "ffmpeg fehlt, VP_REQUIRE_FFMPEG=1"
    );
    eprintln!("ffmpeg nicht verfügbar – Test übersprungen");
    false
}

#[tokio::test]
async fn encodes_job_into_staging_and_emits_events() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let orig_dir = dir.path().join("library").join("Artist");
    std::fs::create_dir_all(&orig_dir).unwrap();
    if !prepare_video(&orig_dir.join("original.mp4"), 3, "160x120") {
        return;
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.>").await.unwrap();
    let child = spawn(&server.url(), dir.path(), work.path());

    let publisher = Publisher::new(client.clone(), Source::new("analyzer", "e2e").unwrap());
    let req: EncodeRequestedV1 = serde_json::from_value(json!({
        "video_id": ID,
        "path": "library/Artist/original.mp4",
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
            if ty == "verify.completed" || ty == "encode.skipped" || ty == "encode.failed" {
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
    let library = dir.path().join("library/Artist/original.mp4");
    assert!(library.is_file(), "library file must stay untouched");
}

/// The library file moved after the request: the encoder asks the catalog for the current
/// `stored_path` (`vp.catalog.video.get`) and encodes from there.
#[tokio::test]
async fn moved_library_file_is_resolved_via_catalog() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let new_dir = dir.path().join("library").join("Neu");
    std::fs::create_dir_all(&new_dir).unwrap();
    if !prepare_video(&new_dir.join("moved.mp4"), 3, "160x120") {
        return;
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut get = client.subscribe("vp.catalog.video.get").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = get.next().await {
            let resp = json!({
                "video_id": ID, "status": "stored", "original_name": "original.mp4",
                "origin": "manual", "sha256_original": "a".repeat(64),
                "stored_path": "library/Neu/moved.mp4",
                "source": { "audio_codecs": [] }
            });
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();
    let child = spawn(&server.url(), dir.path(), work.path());

    let publisher = Publisher::new(client.clone(), Source::new("analyzer", "e2e").unwrap());
    let req: EncodeRequestedV1 = serde_json::from_value(json!({
        "video_id": ID,
        "path": "library/Artist/original.mp4",
        "original_name": "original.mp4",
        "profile": PROFILE,
    }))
    .unwrap();

    let mut started_path = None;
    let mut published = false;
    let result = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            let ty = env["type"].as_str().unwrap_or_default();
            if ty == "service.heartbeat" && !published {
                publisher
                    .publish_to(PROFILE, &req, &EventContext::origin())
                    .await
                    .unwrap();
                published = true;
            }
            if ty == "encode.started" {
                started_path = env["data"]["path"].as_str().map(str::to_owned);
            }
            if matches!(ty, "verify.completed" | "encode.skipped" | "encode.failed") {
                assert_eq!(ty, "verify.completed", "{env}");
                assert_eq!(env["data"]["original_path"], "library/Neu/moved.mp4");
                break;
            }
        }
    })
    .await;
    stop(child);
    result.expect("Events innerhalb von 120 s");
    assert_eq!(started_path.as_deref(), Some("library/Neu/moved.mp4"));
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
            if env["type"] == "service.heartbeat"
                && env["data"]["service"] == "encoder"
                && env["data"]["status"] == "degraded"
                && env["data"]["status_detail"]
                    .as_str()
                    .is_some_and(|d| d.contains("Freigabe nicht erreichbar"))
            {
                break;
            }
        }
    })
    .await;
    stop(child);
    result.expect("Heartbeat `degraded` innerhalb von 60 s");
}

/// Shutdown während des Encodings: keine Bestätigung, Neuzustellung an eine zweite Instanz,
/// die den Job abschließt; nie ein `out.*` ohne vorherige `.part` in `staging/<id>/`.
#[tokio::test]
async fn shutdown_during_encode_redelivers_and_completes() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work_a = tempfile::tempdir().unwrap();
    let work_b = tempfile::tempdir().unwrap();
    let orig_dir = dir.path().join("library").join("Artist");
    std::fs::create_dir_all(&orig_dir).unwrap();
    // Lang genug, dass das Encoding auch auf schnellen Maschinen mehrere Sekunden dauert.
    if !prepare_video(&orig_dir.join("original.mp4"), 60, "640x360") {
        return;
    }

    // Beobachter: `out.mp4` darf erst erscheinen, nachdem `.part` gesehen wurde
    // (oder das Encoding laut Events abgeschlossen ist).
    let staged = dir.path().join("staging").join(ID);
    let seen_part = Arc::new(AtomicBool::new(false));
    let encode_done = Arc::new(AtomicBool::new(false));
    let violation = Arc::new(AtomicBool::new(false));
    let observer = {
        let (staged, seen_part, encode_done, violation) = (
            staged.clone(),
            seen_part.clone(),
            encode_done.clone(),
            violation.clone(),
        );
        tokio::spawn(async move {
            loop {
                // `out.mp4` zuerst prüfen: Erscheint es zwischen den Prüfungen, ist `.part`
                // dem Rename sicher vorausgegangen und wird beim nächsten Durchlauf gesehen.
                let out = staged.join("out.mp4").exists();
                if staged.join("out.mp4.part").exists() {
                    seen_part.store(true, Ordering::SeqCst);
                }
                if out && !seen_part.load(Ordering::SeqCst) && !encode_done.load(Ordering::SeqCst) {
                    violation.store(true, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    };

    let client = async_nats::connect(server.url()).await.unwrap();
    let mut sub = client.subscribe("vp.>").await.unwrap();
    let child_a = spawn(&server.url(), dir.path(), work_a.path());

    let publisher = Publisher::new(client.clone(), Source::new("analyzer", "e2e").unwrap());
    let req: EncodeRequestedV1 = serde_json::from_value(json!({
        "video_id": ID,
        "path": "library/Artist/original.mp4",
        "original_name": "original.mp4",
        "profile": PROFILE,
    }))
    .unwrap();

    // Phase 1: Encoder A bis zum laufenden Encoding bringen.
    let (mut published, mut started, mut progressed) = (false, false, false);
    let phase1 = tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            match env["type"].as_str().unwrap_or_default() {
                "service.heartbeat" if !published => {
                    publisher
                        .publish_to(PROFILE, &req, &EventContext::origin())
                        .await
                        .unwrap();
                    published = true;
                }
                "encode.started" => started = true,
                "encode.progress" if started => progressed = true,
                "verify.completed" | "encode.skipped" | "encode.failed" | "encode.completed" => {
                    panic!("Job endete vor dem Shutdown: {env}")
                }
                _ => {}
            }
            if started && progressed {
                break;
            }
        }
    })
    .await;
    if phase1.is_err() {
        stop(child_a);
        observer.abort();
        panic!("encode.started/encode.progress von Encoder A innerhalb von 120 s erwartet");
    }
    stop(child_a);

    // Nach A: keine Ergebnis-Events, kein `out.*` in staging.
    let mut after_a = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            after_a.push(env["type"].as_str().unwrap_or_default().to_owned());
        }
    })
    .await;
    assert!(
        !after_a.iter().any(|t| matches!(
            t.as_str(),
            "verify.completed" | "encode.skipped" | "encode.failed" | "encode.completed"
        )),
        "Ergebnis-Event nach Abbruch: {after_a:?}"
    );
    let leftovers: Vec<_> = std::fs::read_dir(&staged)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("out."))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "staging/{ID} enthält nach dem Abbruch: {leftovers:?}"
    );

    // Phase 2: Encoder B erhält die Nachricht erneut (attempt >= 2) und schließt ab.
    let child_b = spawn(&server.url(), dir.path(), work_b.path());
    let (mut redelivered, mut completed) = (false, 0);
    let phase2 = tokio::time::timeout(Duration::from_secs(240), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            match env["type"].as_str().unwrap_or_default() {
                "encode.started" if env["data"]["attempt"].as_u64() >= Some(2) => {
                    redelivered = true;
                }
                "encode.completed" => encode_done.store(true, Ordering::SeqCst),
                "verify.completed" => {
                    completed += 1;
                    break;
                }
                "encode.skipped" | "encode.failed" => panic!("Job nicht abgeschlossen: {env}"),
                _ => {}
            }
        }
    })
    .await;
    // Kurz nachlauschen, um ein doppeltes `verify.completed` zu erkennen.
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            if env["type"] == "verify.completed" {
                completed += 1;
            }
        }
    })
    .await;
    stop(child_b);
    observer.abort();
    phase2.expect("Neuzustellung und verify.completed innerhalb von 240 s");

    assert!(redelivered, "kein encode.started mit attempt >= 2");
    assert_eq!(completed, 1, "genau ein verify.completed erwartet");
    assert!(
        !violation.load(Ordering::SeqCst),
        "out.mp4 erschien ohne vorherige .part-Datei"
    );
    assert!(
        staged.join("out.mp4").is_file(),
        "staging/{ID}/out.mp4 fehlt"
    );
    assert!(!staged.join("out.mp4.part").exists());
}
