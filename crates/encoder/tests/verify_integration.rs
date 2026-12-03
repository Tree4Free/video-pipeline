//! Integrationstests der Verifikation (Design-Doc 6.6) mit echtem ffmpeg/ffprobe.
//!
//! Fehlt ffmpeg, werden die Tests übersprungen – außer `VP_REQUIRE_FFMPEG` ist
//! gesetzt (in CI), dann schlagen sie fehl.

use std::path::{Path, PathBuf};
use std::process::Command;

use vp_encoder::PlanMode;
use vp_encoder::config::{EncoderConfig, ToolPaths};
use vp_encoder::verify::{
    SizeDecision, Verifier, VerifyCheck, VerifyExpectation, VerifyInput, VerifyReport,
};

const CLIP_SECONDS: f64 = 5.0;

fn have_tools() -> bool {
    let ok = ["ffmpeg", "ffprobe"].iter().all(|bin| {
        Command::new(bin)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    if !ok {
        assert!(
            std::env::var_os("VP_REQUIRE_FFMPEG").is_none(),
            "ffmpeg/ffprobe fehlen, VP_REQUIRE_FFMPEG ist gesetzt"
        );
        eprintln!("ffmpeg/ffprobe fehlen – Test übersprungen");
    }
    ok
}

/// 5 s, 320×240, MPEG-4 Part 2 + AAC in MP4 (`+faststart`), mit Rauschen, damit `mdat` groß genug ist.
fn make_clip(dir: &Path) -> PathBuf {
    let clip = dir.join("clip.mp4");
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "testsrc2=size=320x240:rate=25:duration={CLIP_SECONDS}"
        ))
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "sine=frequency=440:sample_rate=48000:duration={CLIP_SECONDS}"
        ))
        .args(["-vf", "noise=alls=40:allf=t"])
        .args(["-c:v", "mpeg4", "-q:v", "3", "-c:a", "aac"])
        .args(["-movflags", "+faststart"])
        .arg(&clip)
        .output()
        .expect("ffmpeg startet");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    clip
}

fn expectation() -> VerifyExpectation {
    VerifyExpectation {
        video_codec: "mpeg4".into(),
        duration_s: CLIP_SECONDS,
        audio_streams: 1,
        max_duration_diff_s: 1.0,
    }
}

async fn verify(original: &Path, result: &Path, exp: &VerifyExpectation) -> VerifyReport {
    let verifier = Verifier::from_config(&EncoderConfig::default(), &ToolPaths::default());
    let original_bytes = std::fs::metadata(original).unwrap().len();
    verifier
        .verify(VerifyInput {
            original,
            original_bytes,
            result,
            mode: PlanMode::Encode,
            expect: exp,
        })
        .await
        .unwrap()
}

fn failed_checks(report: VerifyReport) -> Vec<VerifyCheck> {
    match report {
        VerifyReport::Failed { failed_checks, .. } => failed_checks,
        VerifyReport::Passed { .. } => panic!("Verifikation hätte scheitern müssen"),
    }
}

#[tokio::test]
async fn intact_file_passes() {
    if !have_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(dir.path());
    // Original = dieselbe Datei: gleich groß, also nicht kleiner → Skip (v0.7).
    match verify(&clip, &clip, &expectation()).await {
        VerifyReport::Passed {
            result, size, vmaf, ..
        } => {
            assert_eq!(result.video_codec, "mpeg4");
            assert!((result.duration_s - CLIP_SECONDS).abs() < 0.5);
            assert_eq!(result.audio_streams.len(), 1);
            assert_eq!(size, SizeDecision::Skip);
            assert_eq!(vmaf, None);
        }
        VerifyReport::Failed {
            failed_checks,
            detail,
        } => panic!("unbeschädigte Datei scheitert: {failed_checks:?} {detail}"),
    }
}

#[tokio::test]
async fn truncated_file_fails_decode() {
    if !have_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(dir.path());
    let data = std::fs::read(&clip).unwrap();
    let cut = dir.path().join("truncated.mp4");
    std::fs::write(&cut, &data[..data.len() / 2]).unwrap();
    let checks = failed_checks(verify(&clip, &cut, &expectation()).await);
    assert!(checks.contains(&VerifyCheck::Decode), "{checks:?}");
}

#[tokio::test]
async fn corrupted_bytes_fail_decode() {
    if !have_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(dir.path());
    let mut data = std::fs::read(&clip).unwrap();
    // +faststart: moov vorn, mdat dahinter – die Mitte liegt im mdat.
    let mid = data.len() / 2;
    let end = (mid + 64 * 1024).min(data.len());
    data[mid..end].fill(0xFF);
    let bad = dir.path().join("corrupted.mp4");
    std::fs::write(&bad, &data).unwrap();
    let checks = failed_checks(verify(&clip, &bad, &expectation()).await);
    assert!(checks.contains(&VerifyCheck::Decode), "{checks:?}");
}

#[tokio::test]
async fn duration_mismatch_detected() {
    if !have_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(dir.path());
    let exp = VerifyExpectation {
        duration_s: CLIP_SECONDS + 3.0,
        ..expectation()
    };
    let checks = failed_checks(verify(&clip, &clip, &exp).await);
    assert_eq!(checks, vec![VerifyCheck::Duration]);
}
