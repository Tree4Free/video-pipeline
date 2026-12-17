use serde_json::Value;
use vp_core::probe::ProbeInfo;

use super::testing::{MockRemuxTools, Mode};
use super::*;

fn mkv_probe() -> ProbeInfo {
    let mut p: Value = serde_json::json!({
        "container": "matroska,webm",
        "video_codec": "h264",
        "width": 1920,
        "height": 1080,
        "hdr": "sdr",
        "duration_s": 100.0,
        "size_bytes": 1_000_000,
        "audio_streams": [],
        "subtitle_streams": []
    });
    p["video_codec"] = "h264".into();
    p["audio_streams"] = serde_json::json!([{"codec": "aac"}, {"codec": "ac3"}]);
    p["subtitle_streams"] = serde_json::json!([{"codec": "subrip", "kind": "text"}]);
    p["duration_s"] = 100.0.into();
    serde_json::from_value(p).unwrap()
}

fn spec() -> RemuxSpec {
    RemuxSpec {
        hvc1: false,
        subtitles_to_mov_text: true,
    }
}

fn mp4_of(source: &ProbeInfo) -> ProbeInfo {
    MockRemuxTools::for_source(source)
        .probe_result
        .lock()
        .unwrap()
        .clone()
}

#[test]
fn structure_of_an_equal_remux_is_ok() {
    let s = mkv_probe();
    assert_eq!(check_structure(&s, &mp4_of(&s)), Ok(()));
}

#[test]
fn structure_check_rejects_differences() {
    let s = mkv_probe();
    let ok = mp4_of(&s);
    let edit = |f: &dyn Fn(&mut Value)| -> ProbeInfo {
        let mut v = serde_json::to_value(&ok).unwrap();
        f(&mut v);
        serde_json::from_value(v).unwrap()
    };
    let cases: Vec<(ProbeInfo, &str)> = vec![
        (
            edit(&|v| v["container"] = "matroska,webm".into()),
            "not mp4",
        ),
        (edit(&|v| v["video_codec"] = "hevc".into()), "video codec"),
        (
            edit(&|v| v["audio_streams"] = serde_json::json!([{"codec": "aac"}])),
            "audio streams",
        ),
        (
            edit(&|v| v["audio_streams"] = serde_json::json!([{"codec": "ac3"}, {"codec": "aac"}])),
            "audio streams",
        ),
        (
            edit(&|v| {
                v["audio_streams"] = serde_json::json!([{"codec": "aac"}, {"codec": "opus"}])
            }),
            "audio streams",
        ),
        (
            edit(&|v| v["subtitle_streams"] = serde_json::json!([])),
            "subtitle streams",
        ),
        (edit(&|v| v["duration_s"] = 98.5.into()), "duration"),
        (edit(&|v| v["duration_s"] = 101.5.into()), "duration"),
    ];
    for (result, needle) in cases {
        let err = check_structure(&s, &result).unwrap_err();
        assert!(err.contains(needle), "{err} should contain {needle}");
    }
    // Within one second is fine.
    let near = edit(&|v| v["duration_s"] = 100.9.into());
    assert_eq!(check_structure(&s, &near), Ok(()));
}

#[test]
fn structure_check_compares_known_optional_fields_only() {
    let mut s = mkv_probe();
    let mut r = mp4_of(&s);
    s.attachment_count = None;
    r.attachment_count = Some(1);
    assert_eq!(check_structure(&s, &r), Ok(()));
    s.attachment_count = Some(0);
    assert!(check_structure(&s, &r).unwrap_err().contains("attachments"));
    s.attachment_count = None;
    s.extra_video_streams = Some(0);
    r.extra_video_streams = Some(1);
    assert!(check_structure(&s, &r).unwrap_err().contains("extra video"));
    s.extra_video_streams = None;
    s.cover_art = Some(false);
    r.cover_art = Some(true);
    assert!(check_structure(&s, &r).unwrap_err().contains("cover"));
}

struct Dirs {
    _dir: tempfile::TempDir,
    src: std::path::PathBuf,
    part: std::path::PathBuf,
}

fn dirs() -> Dirs {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("original.mkv");
    std::fs::write(&src, "original").unwrap();
    let part = dir.path().join("staging/remux.mp4.part");
    Dirs {
        _dir: dir,
        src,
        part,
    }
}

#[tokio::test]
async fn success_returns_hash_and_probe_and_keeps_part() {
    let d = dirs();
    let s = mkv_probe();
    let tools = MockRemuxTools::for_source(&s);
    let r = remux_and_check(&tools, &d.src, &d.part, &spec(), &s)
        .await
        .unwrap();
    assert_eq!(r.result.container.as_str(), "mov,mp4,m4a,3gp,3g2,mj2");
    // SHA-256 of "remuxed".
    assert_eq!(r.sha256.len(), 64);
    assert_eq!(std::fs::read_to_string(&d.part).unwrap(), "remuxed");
    assert_eq!(std::fs::read_to_string(&d.src).unwrap(), "original");
    assert_eq!(
        tools.packet_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
async fn ffmpeg_failure_removes_the_part_and_keeps_the_source() {
    let d = dirs();
    let s = mkv_probe();
    let tools = MockRemuxTools::for_source(&s);
    tools.set_remux(Mode::Fail("boom".into()));
    let err = remux_and_check(&tools, &d.src, &d.part, &spec(), &s)
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Failed(m) if m == "boom"));
    assert!(!d.part.exists());
    assert!(d.src.exists());
}

#[tokio::test]
async fn deviating_probe_fails_the_check_and_removes_the_part() {
    let d = dirs();
    let s = mkv_probe();
    let tools = MockRemuxTools::for_source(&s);
    tools.probe_result.lock().unwrap().audio_streams.pop();
    let err = remux_and_check(&tools, &d.src, &d.part, &spec(), &s)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ToolError::Failed(m) if m.contains("structure check")),
        "{err:?}"
    );
    assert!(!d.part.exists());
    // The packet pass is only run after the structure check.
    assert_eq!(
        tools.packet_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn failing_packet_pass_fails_and_removes_the_part() {
    let d = dirs();
    let s = mkv_probe();
    let tools = MockRemuxTools::for_source(&s);
    tools.set_packet(Mode::Fail("corrupt packet".into()));
    let err = remux_and_check(&tools, &d.src, &d.part, &spec(), &s)
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Failed(_)));
    assert!(!d.part.exists());
}

#[tokio::test]
async fn unavailable_tool_is_reported_as_such() {
    let d = dirs();
    let s = mkv_probe();
    let tools = MockRemuxTools::for_source(&s);
    tools.set_remux(Mode::Unavailable);
    let err = remux_and_check(&tools, &d.src, &d.part, &spec(), &s)
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Unavailable(_)));
}

#[tokio::test]
async fn stale_part_of_an_earlier_run_is_replaced() {
    let d = dirs();
    std::fs::create_dir_all(d.part.parent().unwrap()).unwrap();
    std::fs::write(&d.part, "stale and longer than the new output").unwrap();
    let s = mkv_probe();
    let tools = MockRemuxTools::for_source(&s);
    remux_and_check(&tools, &d.src, &d.part, &spec(), &s)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&d.part).unwrap(), "remuxed");
}
