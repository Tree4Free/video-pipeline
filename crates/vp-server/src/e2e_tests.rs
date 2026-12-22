//! End-to-end: a real `vp-hash-worker` hashes a real video through the HTTP API.

use std::time::Duration;

use tokio_util::sync::CancellationToken;
use vp_catalog::hash_workers;
use vp_catalog::jobs::{self, JobKind};
use vp_catalog::videos::{self, NewVideo, Origin, VideoStatus};
use vp_core::paths::LogicalPath;
use vp_hash_api::{SettingsSync, SourceAccess};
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
    // The download variant also covers a worker added with its id only that syncs its
    // settings with the server.
    let sync = access == SourceAccess::Download;
    app.db
        .call(move |c| {
            if sync {
                hash_workers::insert_pending(c, "remote", &hash, 50)
            } else {
                hash_workers::insert_remote(c, "remote", "Remote", &hash, 50, 2)
            }
        })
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
        sync: sync.then(SettingsSync::default),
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
    let stats = app
        .db
        .call(|c| vp_catalog::hash_runs::current(c))
        .await
        .unwrap();
    let day = &stats["remote"].last_day;
    assert_eq!(
        (day.ok, day.failed),
        (1, 0),
        "the run counts for the statistics"
    );
    assert!(day.avg_seconds.is_some());
    if sync {
        assert_eq!((w.name.as_str(), w.max_concurrent), ("test", 1));
        assert!(!w.awaits_first_connection());
    }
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

/// The whole pipeline: inbox → ingest → probe → hash → match → sort, a re-encoded copy waits
/// as a duplicate, a broken file is rejected.
#[tokio::test(flavor = "multi_thread")]
async fn inbox_to_library() {
    let dir = tempfile::tempdir().unwrap();
    let app: App = app::tests::test_app(dir.path());
    let scratch = dir.path().join("scratch");
    let original = scratch.join("clip.mp4");
    if make_video(&original).is_none() {
        return;
    }
    let copy = scratch.join("copy.mp4");
    assert!(
        std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&original)
            .args([
                "-vf",
                "scale=256:192",
                "-crf",
                "35",
                "-pix_fmt",
                "yuv420p",
                "-y"
            ])
            .arg(&copy)
            .status()
            .unwrap()
            .success()
    );
    app.db
        .call(|c| {
            let mut s = vp_analyzer::settings::AnalyzerSettings::default();
            s.inbox.stability_period_s = 0;
            s.inbox.scan_interval_s = 1;
            s.probe.min_duration_s = 1.0;
            vp_analyzer::settings::save(c, &s)
        })
        .await
        .unwrap();
    // Only known artists are assigned.
    app.db
        .call(|c| vp_catalog::artists::find_or_create(c, "Some Artist"))
        .await
        .unwrap();
    let inbox = app.storage.root().join("inbox");
    std::fs::create_dir_all(inbox.join("Drop")).unwrap();
    std::fs::rename(&original, inbox.join("Drop/Some Artist - Some Song.mp4")).unwrap();
    std::fs::write(inbox.join("broken.mp4"), b"not a video").unwrap();

    let shutdown = CancellationToken::new();
    let tasks = crate::tasks::spawn_all(&app, shutdown.clone());

    let find = |name: &'static str| {
        let app = app.clone();
        async move {
            for _ in 0..600 {
                let v = app
                    .db
                    .call(move |c| {
                        Ok(c.query_row(
                            "SELECT id FROM videos WHERE original_name = ?1",
                            [name],
                            |r| r.get::<_, i64>(0),
                        )
                        .ok())
                    })
                    .await
                    .unwrap();
                if let Some(id) = v {
                    return vp_core::VideoId(id);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("{name} was not ingested");
        }
    };
    let song = find("Some Artist - Some Song.mp4").await;
    wait_for(&app, song, |v| v.status == VideoStatus::Stored).await;
    let broken = find("broken.mp4").await;
    wait_for(&app, broken, |v| v.status == VideoStatus::Rejected).await;

    std::fs::rename(&copy, inbox.join("Another Name.mp4")).unwrap();
    let dup = find("Another Name.mp4").await;
    wait_for(&app, dup, |v| {
        v.status == VideoStatus::Duplicate
            && v.path
                .as_ref()
                .is_some_and(|p| p.as_str().starts_with("duplicates/"))
    })
    .await;

    // Every page renders with real data, and the decision goes through the web UI.
    let web = app::router(app.clone());
    for page in [
        "/",
        "/videos",
        "/videos?status=STORED&q=song",
        "/duplicates",
        "/unsorted",
        "/artists",
        "/rejects",
        "/trash",
        "/workers",
        "/settings",
    ] {
        let (status, body) = crate::web_tests::get(&web, page).await;
        assert_eq!(status, 200, "{page}: {body}");
    }
    let (_, body) = crate::web_tests::get(&web, "/duplicates").await;
    assert!(body.contains("Another Name.mp4"), "{body}");
    // The copy is smaller and blurrier, so the page suggests keeping the library video.
    assert!(body.contains("Suggest: keep library"), "{body}");
    assert!(body.contains("Keep library video · suggested"), "{body}");
    assert!(body.contains("256x192"), "{body}");
    let (_, body) = crate::web_tests::get(&web, "/rejects").await;
    assert!(
        body.contains("broken.mp4") || body.contains("rejected/"),
        "{body}"
    );
    for id in [song, broken, dup] {
        let (status, body) = crate::web_tests::get(&web, &format!("/videos/{}", id.0)).await;
        assert_eq!(status, 200, "{body}");
    }
    let (status, _) = crate::web_tests::post(
        &web,
        &format!("/duplicates/{}/resolve", dup.0),
        "action=keep_both",
    )
    .await;
    assert_eq!(status, 303);
    wait_for(&app, dup, |v| v.status == VideoStatus::Unorganized).await;

    shutdown.cancel();
    for t in tasks {
        t.await.unwrap();
    }
    let (s, b, d, dups) = app
        .db
        .call(move |c| {
            Ok((
                videos::get(c, song)?,
                videos::get(c, broken)?,
                videos::get(c, dup)?,
                vp_catalog::duplicates::for_video(c, dup)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        s.path.unwrap().as_str(),
        "library/pqrs/Some Artist/Some Artist - Some Song.mp4"
    );
    assert!(b.path.unwrap().as_str().starts_with("rejected/"));
    assert_eq!(
        d.path.unwrap().as_str(),
        "library/_Unsortiert/Another Name.mp4"
    );
    assert_eq!(dups.len(), 1);
    assert_eq!(dups[0].existing_id, song);
    assert!(dups[0].new_is_better == Some(false), "{dups:?}");
    // Folders of the moved files are gone; the inbox subfolder stays until the cleanup.
    assert!(!app.storage.root().join(format!("work/{song}")).exists());
}

/// Import of an existing library: videos are probed, hashed and matched but stay where they
/// are; a copy inside the library waits as a duplicate in place.
#[tokio::test(flavor = "multi_thread")]
async fn import_keeps_the_library_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let app: App = app::tests::test_app(dir.path());
    let root = app.storage.root().to_owned();
    let song = root.join("library/abc/Artist A/Song.mp4");
    if make_video(&song).is_none() {
        return;
    }
    let copy = root.join("library/_Unsortiert/copy.mp4");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    assert!(
        std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&song)
            .args([
                "-vf",
                "scale=256:192",
                "-crf",
                "35",
                "-pix_fmt",
                "yuv420p",
                "-y"
            ])
            .arg(&copy)
            .status()
            .unwrap()
            .success()
    );

    let report = vp_sorter::import::import_library(
        &app.db,
        &app.bus,
        &app.storage,
        &vp_sorter::naming::SorterConfig::default(),
        &vp_sorter::import::ImportOptions {
            dry_run: false,
            extensions: vec!["mp4".into()],
        },
    )
    .await
    .unwrap();
    assert_eq!(report.imported, 2);

    let shutdown = CancellationToken::new();
    let tasks = crate::tasks::spawn_all(&app, shutdown.clone());
    let by_path = |p: &'static str| {
        let app = app.clone();
        async move {
            app.db
                .call(move |c| videos::find_by_path(c, &LogicalPath::new(p).unwrap()))
                .await
                .unwrap()
                .unwrap()
                .id
        }
    };
    let a = by_path("library/abc/Artist A/Song.mp4").await;
    let b = by_path("library/_Unsortiert/copy.mp4").await;
    let settled = |v: &videos::Video| {
        matches!(
            v.status,
            VideoStatus::Stored | VideoStatus::Unorganized | VideoStatus::Duplicate
        )
    };
    wait_for(&app, a, settled).await;
    wait_for(&app, b, settled).await;
    let (va, vb) = app
        .db
        .call(move |c| Ok((videos::get(c, a)?, videos::get(c, b)?)))
        .await
        .unwrap();
    // Short clips are kept on import, and nothing moved.
    assert_eq!(
        va.path.as_ref().unwrap().as_str(),
        "library/abc/Artist A/Song.mp4"
    );
    assert_eq!(
        vb.path.as_ref().unwrap().as_str(),
        "library/_Unsortiert/copy.mp4"
    );
    let (dup, kept) = if vb.status == VideoStatus::Duplicate {
        (vb, va)
    } else {
        (va, vb)
    };
    assert_eq!(dup.status, VideoStatus::Duplicate);
    assert!(matches!(
        kept.status,
        VideoStatus::Stored | VideoStatus::Unorganized
    ));

    app.analyzer
        .resolve(dup.id, vp_analyzer::decisions::Decision::KeepBoth)
        .await
        .unwrap();
    wait_for(&app, dup.id, |v| {
        matches!(v.status, VideoStatus::Stored | VideoStatus::Unorganized)
    })
    .await;
    shutdown.cancel();
    for t in tasks {
        t.await.unwrap();
    }
    let (va, vb) = app
        .db
        .call(move |c| Ok((videos::get(c, a)?, videos::get(c, b)?)))
        .await
        .unwrap();
    assert_eq!(va.status, VideoStatus::Stored);
    assert_eq!(va.sort_rule.as_deref(), Some("import"));
    assert_eq!(vb.status, VideoStatus::Unorganized);
    assert_eq!(
        vb.path.as_ref().unwrap().as_str(),
        "library/_Unsortiert/copy.mp4"
    );
    assert!(song.exists() && copy.exists());
}
