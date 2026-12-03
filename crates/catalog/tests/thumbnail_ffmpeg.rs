//! Echter ffmpeg-Lauf. Übersprungen ohne ffmpeg, außer `VP_REQUIRE_FFMPEG=1` (CI).

use std::process::Command;
use std::sync::Arc;

use vp_catalog::db::videos::{EncodeInfo, MediaInfo, Video, VideoStatus};
use vp_catalog::thumbnails::{FfmpegExtractor, ThumbnailService};
use vp_common::paths::StorageRoot;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[tokio::test]
async fn real_ffmpeg_produces_jpeg() {
    if !ffmpeg_available() {
        assert!(
            std::env::var("VP_REQUIRE_FFMPEG").as_deref() != Ok("1"),
            "ffmpeg is required but not installed"
        );
        eprintln!("skipped: ffmpeg not installed");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let clip = root.path().join("clip.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=3:size=640x360:rate=10",
        ])
        .args(["-pix_fmt", "yuv420p", "-y"])
        .arg(&clip)
        .status()
        .unwrap();
    assert!(status.success());

    let cache = tempfile::tempdir().unwrap();
    let svc = ThumbnailService::new(
        Arc::new(FfmpegExtractor::default()),
        cache.path().to_owned(),
        Some(StorageRoot::new(root.path()).unwrap()),
    );
    let video = Video {
        id: 1,
        correlation_id: "01HCORR".into(),
        original_name: "clip.mp4".into(),
        origin: "manual".into(),
        origin_ref: None,
        status: VideoStatus::Stored,
        status_event_id: None,
        encode_status: Default::default(),
        encode_status_event_id: None,
        encode_detail: None,
        stored_path: Some("clip.mp4".into()),
        replaced_by: None,
        sha256_original: "x".into(),
        sha256_stored: None,
        source: MediaInfo::default(),
        src_hdr: None,
        result: MediaInfo::default(),
        duration_s: Some(3.0),
        encode: EncodeInfo::default(),
        warnings: None,
        created_at: "t".into(),
        updated_at: "t".into(),
    };
    let jpeg = svc.get(&video, None, None, 160).await.unwrap();
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "JPEG start-of-image marker");
    assert!(jpeg.len() > 100);
}
