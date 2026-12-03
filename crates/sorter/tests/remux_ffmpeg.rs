//! Remux (design doc 7.5) with real ffmpeg on generated clips.
//!
//! Without ffmpeg (or libx264/aac) the tests are skipped, unless `VP_REQUIRE_FFMPEG` is set
//! (CI): then they fail.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::Value;
use vp_common::generated::{SortRequestedV1, Ulid};
use vp_common::paths::StorageRoot;
use vp_common::probe::{FfprobeRunner, Prober};
use vp_sorter::library::{
    LibraryEnv, MemoryEmitter, PlaceInput, PlaceOutcome, PlaceSource, SortEvent, place,
};
use vp_sorter::naming::{Artist, ArtistIndex, MatchConfig, SorterConfig};
use vp_sorter::remux::FfmpegTools;

const ID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const EVENT: &str = "01JD7X0000000000000000003M";

fn have_ffmpeg() -> bool {
    let required = std::env::var_os("VP_REQUIRE_FFMPEG").is_some();
    let encoders = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output();
    let ok = encoders.is_ok_and(|o| {
        let list = String::from_utf8_lossy(&o.stdout);
        list.contains("libx264") && list.contains(" aac ")
    });
    if !ok {
        assert!(
            !required,
            "ffmpeg with libx264/aac is missing, VP_REQUIRE_FFMPEG is set"
        );
        eprintln!("ffmpeg with libx264/aac is missing - test skipped");
    }
    ok
}

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg starts");
    assert!(
        out.status.success(),
        "ffmpeg {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const ASS: &str = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\n\
Format: Name, Fontname, Fontsize\nStyle: Default,Arial,20\n\n[Events]\n\
Format: Layer, Start, End, Style, Text\nDialogue: 0,0:00:00.00,0:00:01.00,Default,Hello\n";

/// 2 s H.264/AAC in Matroska at `<dir>/work/<ID>/original.mkv`, optionally with an ASS track.
fn make_clip(dir: &Path, with_ass: bool) {
    let out = dir.join(format!("work/{ID}/original.mkv"));
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let out = out.to_str().unwrap().to_owned();
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc=duration=2:size=160x120:rate=25",
        "-f",
        "lavfi",
        "-i",
        "sine=duration=2",
    ];
    let ass = dir.join("subs.ass");
    let ass_s = ass.to_str().unwrap().to_owned();
    if with_ass {
        std::fs::write(&ass, ASS).unwrap();
        args.extend(["-i", &ass_s]);
    }
    args.extend(["-map", "0:v", "-map", "1:a"]);
    if with_ass {
        args.extend(["-map", "2:s", "-c:s", "ass"]);
    }
    args.extend([
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-shortest",
        &out,
    ]);
    ffmpeg(&args);
}

async fn request(dir: &Path) -> SortRequestedV1 {
    let probe = Prober::new(FfprobeRunner::new())
        .probe(&dir.join(format!("work/{ID}/original.mkv")))
        .await
        .unwrap();
    let example: Value = serde_json::from_str(include_str!(
        "../../../schemas/examples/sort.requested.v1.json"
    ))
    .unwrap();
    let mut data = example["data"].clone();
    data["video_id"] = ID.into();
    data["path"] = format!("work/{ID}/original.mkv").into();
    data["original_name"] = "Lena Muster - Sommerlied.mkv".into();
    data["source_probe"] = serde_json::to_value(probe).unwrap();
    let o = data.as_object_mut().unwrap();
    o.remove("inbox_relpath");
    o.remove("replaces_video_id");
    o.remove("sha256");
    serde_json::from_value(data).unwrap()
}

fn container_of(path: &Path) -> String {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=format_name"])
        .args(["-of", "default=nw=1:nk=1"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

async fn run(dir: &Path) -> (PlaceOutcome, MemoryEmitter) {
    let storage = StorageRoot::new(dir).unwrap();
    let env = LibraryEnv {
        storage,
        config: Arc::new(SorterConfig::default()),
        artists: Arc::new(ArtistIndex::new(
            &[Artist::new("Lena Muster")],
            MatchConfig::default(),
        )),
    };
    let input = PlaceInput {
        event_id: Ulid::try_from(EVENT).unwrap(),
        source: PlaceSource::Request(Box::new(request(dir).await)),
        replaced: None,
    };
    let tools = FfmpegTools::new("ffmpeg", "ffprobe");
    let em = MemoryEmitter::new();
    let out = place(&input, &env, &tools, &em).await.unwrap();
    (out, em)
}

#[tokio::test]
async fn mkv_with_h264_and_aac_becomes_mp4_and_the_original_goes_to_the_trash() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    make_clip(dir.path(), false);
    let (out, em) = run(dir.path()).await;
    let PlaceOutcome::Placed { path } = out else {
        panic!("{out:?}")
    };
    assert_eq!(path, "library/jkl/Lena Muster/Sommerlied.mp4");
    let lib = dir.path().join(&path);
    assert!(container_of(&lib).contains("mp4"));
    assert!(
        dir.path()
            .join(format!("trash/{ID}/original/original.mkv"))
            .is_file()
    );
    assert!(!dir.path().join(format!("work/{ID}/original.mkv")).exists());
    assert!(
        !dir.path()
            .join(format!("staging/{ID}/remux.mp4.part"))
            .exists()
    );

    let sent = em.sent();
    let types: Vec<_> = sent.iter().map(|e| e.event.event_type()).collect();
    assert_eq!(types, ["sort.completed", "trash.added"]);
    let SortEvent::Completed(c) = &sent[0].event else {
        panic!()
    };
    assert_eq!(c.remuxed, Some(true));
    assert!(c.warnings.is_empty());
    let result = c.result.as_ref().unwrap();
    assert!(result.container.contains("mp4"));
    assert_eq!(result.video_codec.as_str(), "h264");
    assert_eq!(result.size_bytes, std::fs::metadata(&lib).unwrap().len());
    assert_eq!(c.sha256.as_ref().unwrap().as_str().len(), 64);
}

#[tokio::test]
async fn mkv_with_ass_subtitles_keeps_the_container_with_remux_skipped() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    make_clip(dir.path(), true);
    let (out, em) = run(dir.path()).await;
    let PlaceOutcome::Placed { path } = out else {
        panic!("{out:?}")
    };
    assert_eq!(path, "library/jkl/Lena Muster/Sommerlied.mkv");
    assert!(container_of(&dir.path().join(&path)).contains("matroska"));
    assert!(!dir.path().join("trash").exists());

    let sent = em.sent();
    assert_eq!(sent.len(), 1);
    let SortEvent::Completed(c) = &sent[0].event else {
        panic!()
    };
    assert_eq!(c.remuxed, Some(false));
    assert_eq!(c.warnings.len(), 1);
    assert_eq!(c.warnings[0].code.as_str(), "REMUX_SKIPPED");
    assert!(c.warnings[0].message.contains("ass"));
}
