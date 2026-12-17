//! End-to-end: a real `vp-hash-worker` hashes a real video through the HTTP API.

use std::time::Duration;

use tokio_util::sync::CancellationToken;
use vp_catalog::hash_workers;
use vp_catalog::jobs::{self, JobKind};
use vp_catalog::videos::{self, NewVideo, Origin, VideoStatus};
use vp_core::paths::LogicalPath;
use vp_hash_api::SourceAccess;
use vp_hash_worker::status::Reporter;
use vp_hash_worker::worker::{self, WorkerConfig};

use crate::app::{self, App};

/// Writes a short test video; `None` when ffmpeg is missing and not required.
fn make_video(path: &std::path::Path) -> Option<()> {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=4:size=320x240:rate=25",
        ])
        .args(["-pix_fmt", "yuv420p", "-y"])
        .arg(path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok && std::env::var_os("VP_REQUIRE_FFMPEG").is_some() {
        panic!("ffmpeg is required");
    }
    ok.then_some(())
}

async fn hash_with_remote_worker(access: SourceAccess) {
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let file = app.storage.root().join("work/1/clip.mp4");
    if make_video(&file).is_none() {
        eprintln!("ffmpeg not available, skipped");
        return;
    }
    let video = app
        .db
        .call(|c| {
            videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "clip.mp4".into(),
                    inbox_relpath: None,
                    path: Some(LogicalPath::new("work/1/clip.mp4").unwrap()),
                },
            )
        })
        .await
        .unwrap();
    vp_hasher::results::queue_hash(&app.hasher, video)
        .await
        .unwrap();

    let token = vp_hasher::tokens::generate();
    let hash = vp_hasher::tokens::hash(&token);
    app.db
        .call(move |c| hash_workers::insert_remote(c, "remote", "Remote", &hash, 50, 2))
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, app::router(app.clone())).into_future());

    let shutdown = CancellationToken::new();
    let config = WorkerConfig {
        server: format!("http://{addr}"),
        token,
        name: "test".into(),
        concurrency: 1,
        access: vec![access],
        shared_root: Some(app.storage.root().to_path_buf()),
        work_dir: dir.path().join("worker"),
        tools: Default::default(),
        status: Reporter { enabled: false },
    };
    let worker = tokio::spawn(worker::run(config, shutdown.clone()));

    let mut status = VideoStatus::Ingested;
    for _ in 0..300 {
        status = app
            .db
            .call(move |c| videos::get(c, video))
            .await
            .unwrap()
            .status;
        if status == VideoStatus::Hashed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    shutdown.cancel();
    worker.await.unwrap().unwrap();
    server.abort();

    assert_eq!(status, VideoStatus::Hashed);
    let (v, match_job, w) = app
        .db
        .call(move |c| {
            Ok((
                videos::get(c, video)?,
                jobs::active_job(c, JobKind::Match, video)?,
                hash_workers::get(c, "remote")?,
            ))
        })
        .await
        .unwrap();
    assert!(v.frame_count.unwrap() > 0);
    assert_eq!(
        v.hash_profile,
        Some(app.hasher.settings().await.unwrap().profile.id())
    );
    assert!(match_job.is_some());
    assert!(w.info.is_some(), "handshake recorded");
    // The original file is untouched.
    assert!(file.is_file());
}

#[tokio::test]
async fn remote_worker_downloads_and_hashes() {
    hash_with_remote_worker(SourceAccess::Download).await;
}

#[tokio::test]
async fn remote_worker_reads_shared_mount() {
    hash_with_remote_worker(SourceAccess::SharedPath).await;
}

#[tokio::test]
async fn local_worker_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let app: App = app::tests::test_app(dir.path());
    let file = app.storage.root().join("work/2/clip.mp4");
    if make_video(&file).is_none() {
        return;
    }
    let video = app
        .db
        .call(|c| {
            videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "clip.mp4".into(),
                    inbox_relpath: None,
                    path: Some(LogicalPath::new("work/2/clip.mp4").unwrap()),
                },
            )
        })
        .await
        .unwrap();
    vp_hasher::results::queue_hash(&app.hasher, video)
        .await
        .unwrap();
    let shutdown = CancellationToken::new();
    let local = tokio::spawn(vp_hasher::local::run(app.hasher.clone(), shutdown.clone()));
    let mut status = VideoStatus::Ingested;
    for _ in 0..300 {
        status = app
            .db
            .call(move |c| videos::get(c, video))
            .await
            .unwrap()
            .status;
        if status == VideoStatus::Hashed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    shutdown.cancel();
    local.await.unwrap();
    assert_eq!(status, VideoStatus::Hashed);
}

/// Inserts a video at `path` with a fake SHA-256 (the probe step is not wired yet).
async fn insert_video(app: &App, path: &'static str, sha256: &'static str) -> vp_core::VideoId {
    app.db
        .call(move |c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: path.rsplit('/').next().unwrap().into(),
                    inbox_relpath: None,
                    path: Some(LogicalPath::new(path).unwrap()),
                },
            )?;
            c.execute(
                "UPDATE videos SET sha256 = ?2 WHERE id = ?1",
                rusqlite::params![id.0, sha256],
            )?;
            Ok(id)
        })
        .await
        .unwrap()
}

async fn wait_for(app: &App, video: vp_core::VideoId, done: impl Fn(&videos::Video) -> bool) {
    for _ in 0..600 {
        let v = app.db.call(move |c| videos::get(c, video)).await.unwrap();
        if done(&v) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("video {video} did not reach the expected state");
}

#[tokio::test(flavor = "multi_thread")]
async fn matcher_finds_a_reencoded_copy() {
    let dir = tempfile::tempdir().unwrap();
    let app: App = app::tests::test_app(dir.path());
    let original = app.storage.root().join("work/1/clip.mp4");
    if make_video(&original).is_none() {
        return;
    }
    let copy = app.storage.root().join("work/2/copy.mp4");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&original)
        .args([
            "-vf",
            "scale=256:192",
            "-crf",
            "35",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&copy)
        .status()
        .unwrap()
        .success();
    assert!(ok, "re-encoding failed");

    let shutdown = CancellationToken::new();
    let tasks = crate::tasks::spawn_all(&app, shutdown.clone());

    let a = insert_video(&app, "work/1/clip.mp4", "aaaa").await;
    vp_hasher::results::queue_hash(&app.hasher, a)
        .await
        .unwrap();
    wait_for(&app, a, |v| v.matched_at.is_some()).await;
    let b = insert_video(&app, "work/2/copy.mp4", "bbbb").await;
    vp_hasher::results::queue_hash(&app.hasher, b)
        .await
        .unwrap();
    wait_for(&app, b, |v| v.matched_at.is_some()).await;

    shutdown.cancel();
    for t in tasks {
        t.await.unwrap();
    }
    let (va, vb, dups, sort_a) = app
        .db
        .call(move |c| {
            Ok((
                videos::get(c, a)?,
                videos::get(c, b)?,
                vp_catalog::duplicates::for_video(c, b)?,
                jobs::active_job(c, JobKind::Sort, a)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(va.status, VideoStatus::Hashed);
    assert!(sort_a.is_some(), "the unique video goes on to sorting");
    assert_eq!(vb.status, VideoStatus::Duplicate);
    assert_eq!(dups.len(), 1, "{dups:?}");
    assert_eq!(dups[0].existing_id, a);
    assert_eq!(
        dups[0].match_type,
        vp_core::events::MatchType::Perceptual,
        "{dups:?}"
    );
}
