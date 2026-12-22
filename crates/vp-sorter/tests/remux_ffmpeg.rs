//! The sort job with real ffmpeg: an H.264/AAC Matroska file is remuxed into the library as MP4.
//!
//! Skipped without ffmpeg (libx264 and aac), unless `VP_REQUIRE_FFMPEG` is set (CI).

use std::process::Command;

use vp_catalog::jobs::{self, JobKind, NewJob};
use vp_catalog::videos::{self, NewVideo, Origin, VideoStatus};
use vp_catalog::{Db, artists};
use vp_core::events::EventBus;
use vp_core::paths::{LogicalPath, StorageRoot};
use vp_core::probe::{FfprobeRunner, Prober};
use vp_sorter::Sorter;
use vp_sorter::remux::FfmpegTools;

fn have_ffmpeg() -> bool {
    let ok = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| {
            let list = String::from_utf8_lossy(&o.stdout);
            list.contains("libx264") && list.contains(" aac ")
        });
    if !ok {
        assert!(
            std::env::var_os("VP_REQUIRE_FFMPEG").is_none(),
            "ffmpeg with libx264/aac is required"
        );
        eprintln!("ffmpeg with libx264/aac is missing - test skipped");
    }
    ok
}

#[tokio::test]
async fn mkv_is_remuxed_into_the_library() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let storage = StorageRoot::new(dir.path()).unwrap();
    storage.ensure_layout().unwrap();
    let source = LogicalPath::new("work/1/original.mkv").unwrap();
    let phys = storage.to_physical(&source);
    std::fs::create_dir_all(phys.parent().unwrap()).unwrap();
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=2:size=320x240:rate=25",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
        .args([
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
            "-y",
        ])
        .arg(&phys)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let probe = Prober::new(FfprobeRunner::new())
        .probe(&phys)
        .await
        .unwrap();

    let db = Db::open_in_memory().unwrap();
    let id = db
        .call_blocking(|c| {
            // Only known artists are assigned.
            artists::find_or_create(c, "Test Band")?;
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "Test Band - Test Song.mkv".into(),
                    inbox_relpath: None,
                    path: Some(source.clone()),
                },
            )?;
            videos::set_probe(c, id, &probe, "abc")?;
            videos::set_status(c, id, VideoStatus::Hashed)?;
            jobs::enqueue(c, &NewJob::new(JobKind::Sort, Some(id)))?;
            Ok(id)
        })
        .unwrap();

    let sorter = Sorter::new(
        db.clone(),
        EventBus::new(16),
        storage.clone(),
        FfmpegTools::new("ffmpeg", "ffprobe"),
    );
    assert!(sorter.run_next().await.unwrap());
    let v = db.call_blocking(|c| videos::get(c, id)).unwrap();
    assert_eq!(v.status, VideoStatus::Stored);
    let path = v.path.unwrap();
    assert_eq!(
        path.as_str(),
        "library/tuv/Test Band/Test Band - Test Song.mp4"
    );
    let stored = Prober::new(FfprobeRunner::new())
        .probe(&storage.to_physical(&path))
        .await
        .unwrap();
    assert!(stored.container.split(',').any(|c| c == "mp4"));
    assert_eq!(stored.video_codec, "h264");
    assert!(dir.path().join("trash/1/original.mkv").is_file());
}
