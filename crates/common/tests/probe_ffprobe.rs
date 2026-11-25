//! Optionaler Integrationstest mit echtem `ffmpeg`/`ffprobe`.
//!
//! Wird übersprungen, wenn die Werkzeuge fehlen. Mit `VP_REQUIRE_FFPROBE=1`
//! schlägt er stattdessen fehl.

use std::path::Path;
use std::process::Command;

use vp_common::probe::{FfprobeRunner, HdrFormat, ProbeError, Prober, SubtitleKind};

fn tools_available() -> bool {
    let ok = |bin: &str| {
        Command::new(bin)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let available = ok("ffmpeg") && ok("ffprobe");
    if !available {
        assert!(
            std::env::var_os("VP_REQUIRE_FFPROBE").is_none(),
            "ffmpeg/ffprobe not found but VP_REQUIRE_FFPROBE is set"
        );
        eprintln!("ffmpeg/ffprobe not found – skipping integration test");
    }
    available
}

fn ffmpeg(args: &[&str], out: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg failed for {}", out.display());
}

#[tokio::test]
async fn probes_generated_files() {
    if !tools_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let prober = Prober::new(FfprobeRunner::new());

    // MPEG-4 Part 2 + AAC + Text-Untertitel: nur mit ffmpeg-internen Encodern.
    let srt = dir.path().join("sub.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:01,000\nHallo\n").unwrap();
    let mp4 = dir.path().join("sample.mp4");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x240:r=25:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=d=1",
            "-i",
            srt.to_str().unwrap(),
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
            "-c:s",
            "mov_text",
        ],
        &mp4,
    );
    let info = prober.probe(&mp4).await.unwrap();
    assert_eq!(info.container, "mov,mp4,m4a,3gp,3g2,mj2");
    assert_eq!(info.video_codec, "mpeg4");
    assert_eq!(info.audio_codecs(), ["aac"]);
    assert_eq!((info.width, info.height), (320, 240));
    assert_eq!(info.bit_depth, Some(8));
    assert_eq!(info.hdr, HdrFormat::Sdr);
    assert!((info.fps.unwrap() - 25.0).abs() < 1e-6);
    assert!((info.duration_s - 1.0).abs() < 0.1);
    assert!(info.size_bytes > 0);
    assert_eq!(info.subtitle_streams.len(), 1);
    assert_eq!(info.subtitle_streams[0].kind, SubtitleKind::Text);

    // FFV1 10 Bit mit HLG-Kennzeichnung in Matroska.
    let mkv = dir.path().join("sample.mkv");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=160x120:r=10:d=1",
            // Farbeigenschaften per Filter an den Frames setzen: Ab ffmpeg 7
            // überschreiben die Frame-Eigenschaften die Encoder-Optionen
            // `-color_trc`/`-color_primaries`/`-colorspace`.
            "-vf",
            "setparams=color_trc=arib-std-b67:color_primaries=bt2020:colorspace=bt2020nc",
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "yuv420p10le",
        ],
        &mkv,
    );
    let info = prober.probe(&mkv).await.unwrap();
    assert_eq!(info.container, "matroska,webm");
    assert_eq!(info.video_codec, "ffv1");
    assert_eq!(info.bit_depth, Some(10));
    assert_eq!(info.hdr, HdrFormat::Hlg);
    assert!(info.audio_codecs().is_empty());

    // Nur Audio.
    let m4a = dir.path().join("audio.m4a");
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=1", "-c:a", "aac"], &m4a);
    let err = prober.probe(&m4a).await.unwrap_err();
    assert!(matches!(err, ProbeError::NoVideoStream), "{err:?}");

    // Abgeschnittene Datei.
    let broken = dir.path().join("broken.mp4");
    let bytes = std::fs::read(&mp4).unwrap();
    std::fs::write(&broken, &bytes[..bytes.len().min(1000)]).unwrap();
    let err = prober.probe(&broken).await.unwrap_err();
    assert!(matches!(err, ProbeError::ProcessFailed { .. }), "{err:?}");

    // Nicht vorhandene Datei.
    let err = prober
        .probe(&dir.path().join("missing.mp4"))
        .await
        .unwrap_err();
    assert!(matches!(err, ProbeError::ProcessFailed { .. }), "{err:?}");
}
