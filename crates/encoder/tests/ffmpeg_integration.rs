//! Integrationstests mit echtem ffmpeg an einem erzeugten 3-Sekunden-Clip.
//!
//! Fehlt ffmpeg (oder ein benötigter Encoder), werden die Tests übersprungen –
//! außer `VP_REQUIRE_FFMPEG` ist gesetzt (in CI), dann schlagen sie fehl.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use vp_common::config::effective_config;
use vp_common::probe::{FfprobeRunner, ProbeInfo, Prober};
use vp_encoder::capabilities::{self, TokioToolInvoker};
use vp_encoder::config::{Backend, EncoderConfig, ToolPaths};
use vp_encoder::plan::{PlanIo, ProcessSpec, ProgressChannel, ProgressSource, Step, Tool};
use vp_encoder::runner::{
    CancelToken, PlanProgress, ProcessRunner, RunError, TokioProcessRunner, execute_plan,
};
use vp_encoder::{PlanMode, plan};

fn required() -> bool {
    std::env::var_os("VP_REQUIRE_FFMPEG").is_some()
}

/// Prüft, ob ffmpeg mit den genannten Encodern vorhanden ist.
fn have_ffmpeg(encoders: &[&str]) -> bool {
    let Ok(out) = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        assert!(!required(), "ffmpeg fehlt, VP_REQUIRE_FFMPEG ist gesetzt");
        eprintln!("ffmpeg fehlt – Test übersprungen");
        return false;
    };
    let list = capabilities::parse_ffmpeg_encoders(&String::from_utf8_lossy(&out.stdout));
    let missing: Vec<_> = encoders.iter().filter(|e| !list.contains(**e)).collect();
    if missing.is_empty() {
        return true;
    }
    assert!(
        !required(),
        "Encoder fehlen: {missing:?}, VP_REQUIRE_FFMPEG ist gesetzt"
    );
    eprintln!("Encoder fehlen: {missing:?} – Test übersprungen");
    false
}

fn run(cmd: &mut Command) {
    let out = cmd.output().expect("Prozess startet");
    assert!(
        out.status.success(),
        "{cmd:?} fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 3 s, 320×240, 25 fps, MPEG-4 Part 2 + PCM-Stereo + SRT in MKV.
async fn make_clip(dir: &Path) -> (PathBuf, ProbeInfo) {
    let srt = dir.join("subs.srt");
    std::fs::write(
        &srt,
        "1\n00:00:00,000 --> 00:00:01,500\nHallo\n\n2\n00:00:01,500 --> 00:00:03,000\nWelt\n",
    )
    .unwrap();
    let clip = dir.join("original.mkv");
    run(Command::new("ffmpeg").args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=25:duration=3",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=3",
        "-i",
        srt.to_str().unwrap(),
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:s",
        "-c:v",
        "mpeg4",
        "-q:v",
        "5",
        "-c:a",
        "pcm_s16le",
        "-ac",
        "2",
        "-c:s",
        "srt",
        clip.to_str().unwrap(),
    ]));
    let probe = probe_file(&clip).await;
    (clip, probe)
}

/// Probt mit dem gemeinsamen `Prober`, wie es auch der Job-Ablauf tut.
async fn probe_file(path: &Path) -> ProbeInfo {
    Prober::new(FfprobeRunner::new())
        .probe(path)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Profile aus der Fixture, die wie in Produktion durch `effective_config` läuft.
fn profiles() -> BTreeMap<String, Backend> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles.json");
    let cfg: EncoderConfig = effective_config(Some(&std::fs::read(path).unwrap())).unwrap();
    cfg.profiles
        .iter()
        .map(|(name, p)| (name.to_string(), Backend::from_profile(p).unwrap()))
        .collect()
}

/// Streams der Ausgabe als (codec_type, codec_name, codec_tag_string).
fn probe_output(file: &Path) -> Vec<(String, String, String)> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(file)
        .output()
        .unwrap();
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    json["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            let f = |k: &str| s[k].as_str().unwrap_or_default().to_string();
            (f("codec_type"), f("codec_name"), f("codec_tag_string"))
        })
        .collect()
}

/// Top-Level-Atome einer MP4-Datei in Dateireihenfolge.
fn mp4_atoms(file: &Path) -> Vec<String> {
    let data = std::fs::read(file).unwrap();
    let mut atoms = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        atoms.push(String::from_utf8_lossy(&data[pos + 4..pos + 8]).into_owned());
        let size = match size32 {
            0 => data.len() - pos,
            1 => u64::from_be_bytes(data[pos + 8..pos + 16].try_into().unwrap()) as usize,
            n => n,
        };
        assert!(size >= 8, "ungültige Atomgröße");
        pos += size;
    }
    atoms
}

/// Plant und führt aus, prüft Ergebnis nach 6.5 und Dekodierbarkeit (6.6).
async fn encode_and_verify(profile: &Backend, tools: ToolPaths, expect_codec: &str) {
    let dir = tempfile::tempdir().unwrap();
    let (clip, probe) = make_clip(dir.path()).await;
    let workdir = dir.path().join("work");
    std::fs::create_dir(&workdir).unwrap();
    let p = plan(
        profile,
        &probe,
        &EncoderConfig::default(),
        &PlanIo {
            input: clip,
            workdir,
        },
    )
    .unwrap();
    assert_eq!(p.mode, PlanMode::Encode);

    let runner = TokioProcessRunner::new(tools);
    let seen: Mutex<Vec<PlanProgress>> = Mutex::new(Vec::new());
    execute_plan(
        &runner,
        &p,
        &mut |pr| seen.lock().unwrap().push(pr),
        &CancelToken::new(),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let seen = seen.into_inner().unwrap();
    assert!(!seen.is_empty(), "kein Fortschritt gemeldet");
    let last = seen.last().unwrap();
    assert!(last.step.done, "letzter Fortschritt ohne progress=end");
    assert_eq!(last.overall, Some(1.0));
    let overall: Vec<f64> = seen.iter().filter_map(|p| p.overall).collect();
    assert!(
        overall.windows(2).all(|w| w[0] <= w[1] + 1e-9),
        "Fortschritt nicht monoton: {overall:?}"
    );

    let streams = probe_output(&p.output);
    let video = streams.iter().find(|s| s.0 == "video").unwrap();
    assert_eq!(video.1, expect_codec);
    if expect_codec == "hevc" {
        assert_eq!(video.2, "hvc1");
    }
    let audio: Vec<_> = streams.iter().filter(|s| s.0 == "audio").collect();
    assert_eq!(audio.len(), 1);
    assert_eq!(audio[0].1, "aac", "PCM muss nach AAC umgewandelt werden");
    let subs: Vec<_> = streams.iter().filter(|s| s.0 == "subtitle").collect();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].1, "mov_text");

    let atoms = mp4_atoms(&p.output);
    let moov = atoms.iter().position(|a| a == "moov").unwrap();
    let mdat = atoms.iter().position(|a| a == "mdat").unwrap();
    assert!(moov < mdat, "faststart fehlt: {atoms:?}");

    run(Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(&p.output)
        .args(["-map", "0:v", "-map", "0:a", "-f", "null", "-"]));
}

#[tokio::test]
async fn hevc_x265_end_to_end() {
    if !have_ffmpeg(&["libx265", "aac", "mov_text"]) {
        return;
    }
    encode_and_verify(&profiles()["hevc-x265"], ToolPaths::default(), "hevc").await;
}

#[tokio::test]
async fn av1_svt_mainline_end_to_end() {
    if !have_ffmpeg(&["libsvtav1", "aac", "mov_text"]) {
        return;
    }
    encode_and_verify(&profiles()["av1-svt-mainline"], ToolPaths::default(), "av1").await;
}

/// Writes a stand-in for `SvtAv1EncApp`: a script that encodes y4m from stdin
/// to IVF with ffmpeg/libsvtav1 and prints status lines in the `SvtAv1EncApp` format.
/// It ignores the colour/HDR arguments, so it cannot verify them.
#[cfg(unix)]
fn stand_in(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("SvtAv1EncApp");
    std::fs::write(
        &script,
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do
  case "$1" in -b) out="$2"; shift ;; esac
  shift
done
printf 'Svt[info]: stand-in\n' >&2
printf 'Encoding:    0/  75 Frames @ 0.00 fps | 0.00 kbps\r' >&2
ffmpeg -hide_banner -nostdin -loglevel error -f yuv4mpegpipe -i - -c:v libsvtav1 -preset 12 -f ivf -y "$out" || exit $?
printf 'Encoding:   75/  75 Frames @ 30.00 fps | 100.00 kbps\n' >&2
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// Prüft die Pipe `ffmpeg | SvtAv1EncApp` samt Remux (mit Stand-in, siehe [`stand_in`]).
#[cfg(unix)]
#[tokio::test]
async fn svtav1_essential_pipe_with_stand_in() {
    if !have_ffmpeg(&["libsvtav1", "aac", "mov_text"]) {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let tools = ToolPaths {
        svtav1: stand_in(bin.path()),
        ..Default::default()
    };
    encode_and_verify(&profiles()["av1-svt-essential"], tools, "av1").await;
}

/// Duration in seconds of the first stream of `kind` (`v` or `a`), from ffprobe.
fn stream_duration(file: &Path, kind: &str) -> f64 {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", kind])
        .args(["-show_entries", "stream=duration", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("duration of {kind} in {}: {e}", file.display()))
}

/// A variable frame rate source (3 s at 30 fps, then 3 s at 15 fps, with audio)
/// must stay in sync after the CFR conversion in the pipe (design doc 6.6: ≤ 1 s).
#[cfg(unix)]
#[tokio::test]
async fn svtav1_essential_vfr_stays_in_sync() {
    if !have_ffmpeg(&["libsvtav1", "libx265", "aac", "mov_text"]) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("vfr.mp4");
    run(Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=3",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=15:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=6",
            "-filter_complex",
            "[0:v][1:v]concat=n=2:v=1[v]",
            "-map",
            "[v]",
            "-map",
            "2:a",
            "-fps_mode",
            "vfr",
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&clip));
    let probe = probe_file(&clip).await;
    assert_eq!(
        probe.vfr,
        Some(true),
        "fixture clip must be detected as VFR: {probe:?}"
    );

    let workdir = dir.path().join("work");
    std::fs::create_dir(&workdir).unwrap();
    let p = plan(
        &profiles()["av1-svt-essential"],
        &probe,
        &EncoderConfig::default(),
        &PlanIo {
            input: clip,
            workdir,
        },
    )
    .unwrap();
    assert!(
        p.warnings
            .iter()
            .any(|w| matches!(w, vp_encoder::PlanWarning::VfrConvertedToCfr { .. })),
        "{:?}",
        p.warnings
    );

    let bin = tempfile::tempdir().unwrap();
    let runner = TokioProcessRunner::new(ToolPaths {
        svtav1: stand_in(bin.path()),
        ..Default::default()
    });
    execute_plan(&runner, &p, &mut |_| {}, &CancelToken::new())
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let (video, audio) = (
        stream_duration(&p.output, "v"),
        stream_duration(&p.output, "a"),
    );
    assert!(
        (video - probe.duration_s).abs() <= 1.0,
        "video {video} s vs source {} s",
        probe.duration_s
    );
    assert!(
        (video - audio).abs() <= 0.2,
        "video {video} s vs audio {audio} s"
    );
}

fn have_svtav1() -> bool {
    if Command::new("SvtAv1EncApp").arg("--help").output().is_ok() {
        return true;
    }
    assert!(
        std::env::var_os("VP_REQUIRE_SVTAV1").is_none(),
        "SvtAv1EncApp fehlt, VP_REQUIRE_SVTAV1 ist gesetzt"
    );
    eprintln!("SvtAv1EncApp fehlt – Test übersprungen");
    false
}

/// HDR10 end to end with a real `SvtAv1EncApp`: colour metadata must reach the result.
/// Skipped without `SvtAv1EncApp` in `PATH` (mandatory with `VP_REQUIRE_SVTAV1`).
#[cfg(unix)]
#[tokio::test]
async fn svtav1_essential_hdr10_color_metadata() {
    if !have_ffmpeg(&["libx265", "aac", "mov_text"]) || !have_svtav1() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("hdr10.mkv");
    run(Command::new("ffmpeg")
        .args([
            "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=2,format=yuv420p10le",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:v", "libx265", "-preset", "ultrafast",
            "-color_primaries", "bt2020", "-color_trc", "smpte2084", "-colorspace", "bt2020nc",
            "-x265-params",
            "master-display=G(8500,39850)B(6550,2300)R(35400,14600)WP(15635,16450)L(10000000,50):max-cll=1000,400",
            "-c:a", "pcm_s16le",
        ])
        .arg(&clip));
    let probe = probe_file(&clip).await;
    let workdir = dir.path().join("work");
    std::fs::create_dir(&workdir).unwrap();
    let p = plan(
        &profiles()["av1-svt-essential"],
        &probe,
        &EncoderConfig::default(),
        &PlanIo {
            input: clip,
            workdir,
        },
    )
    .unwrap();
    let runner = TokioProcessRunner::new(ToolPaths::default());
    execute_plan(&runner, &p, &mut |_| {}, &CancelToken::new())
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(&p.output)
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let v = &json["streams"][0];
    assert_eq!(v["color_primaries"], "bt2020");
    assert_eq!(v["color_transfer"], "smpte2084");
    assert_eq!(v["color_space"], "bt2020nc");
    let side = v["side_data_list"].to_string();
    assert!(side.contains("Mastering display metadata"), "{side}");
}

fn endless_step() -> Step {
    Step {
        label: "endless".into(),
        pipeline: vec![ProcessSpec::new(
            Tool::Ffmpeg,
            [
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-nostats",
                "-progress",
                "pipe:1",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25",
                "-f",
                "null",
                "-",
            ]
            .map(String::from)
            .to_vec(),
        )],
        progress: ProgressSource::FfmpegProgress {
            process: 0,
            duration_s: None,
            channel: ProgressChannel::Stdout,
        },
        weight: 1.0,
    }
}

#[tokio::test]
async fn cancel_kills_running_process() {
    if !have_ffmpeg(&[]) {
        return;
    }
    let runner = TokioProcessRunner::new(ToolPaths::default());
    let cancel = CancelToken::new();
    let step = endless_step();
    let c = cancel.clone();
    let mut on_progress = move |_| c.cancel();
    let res = tokio::time::timeout(
        Duration::from_secs(30),
        runner.run_step(&step, &mut on_progress, &cancel),
    )
    .await
    .expect("Abbruch hat nicht gegriffen");
    assert!(matches!(res, Err(RunError::Cancelled)), "{res:?}");
}

#[tokio::test]
async fn failure_reports_stderr_excerpt() {
    if !have_ffmpeg(&[]) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let probe = vp_common::probe::parse_probe_json(include_bytes!(
        "../../common/tests/fixtures/probe/h264_mp4.json"
    ))
    .unwrap();
    let p = plan(
        &Backend::Remux,
        &probe,
        &EncoderConfig::default(),
        &PlanIo {
            input: dir.path().join("does-not-exist.mkv"),
            workdir: dir.path().to_path_buf(),
        },
    )
    .unwrap();
    let runner = TokioProcessRunner::new(ToolPaths::default());
    let err = execute_plan(&runner, &p, &mut |_| {}, &CancelToken::new())
        .await
        .unwrap_err();
    let RunError::Failed { failures, .. } = &err else {
        panic!("unerwarteter Fehler: {err}");
    };
    assert_eq!(failures.len(), 1);
    assert!(
        failures[0].stderr_tail.contains("No such file"),
        "{}",
        failures[0].stderr_tail
    );
    assert!(err.detail().contains("ffmpeg endete mit Code"));
}

#[tokio::test]
async fn missing_binary_is_a_spawn_error() {
    let runner = TokioProcessRunner::new(ToolPaths {
        ffmpeg: "/nonexistent/ffmpeg".into(),
        ..Default::default()
    });
    let err = runner
        .run_step(&endless_step(), &mut |_| {}, &CancelToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, RunError::Spawn { tool: "ffmpeg", .. }),
        "{err}"
    );
}

#[tokio::test]
async fn detects_real_ffmpeg() {
    if !have_ffmpeg(&[]) {
        return;
    }
    let tools = ToolPaths {
        svtav1: "/nonexistent/SvtAv1EncApp".into(),
        ..Default::default()
    };
    let caps = capabilities::detect(&TokioToolInvoker, &tools).await;
    assert!(caps.ffmpeg_version.is_some());
    assert!(caps.ffmpeg_encoders.contains("aac"));
    assert!(caps.ffmpeg_encoders.contains("mov_text"));
    assert_eq!(caps.svtav1_version, None);
    assert!(caps.supports_profile(&Backend::Remux).is_ok());
    assert!(
        caps.supports_profile(&profiles()["av1-svt-essential"])
            .is_err()
    );
}

/// MP4 mit Coverbild (`attached_pic`) als zweitem Videostream. Der MP4-Muxer legt
/// angehängte Bilder hinter das Video; ein Quell-Layout mit vorangestelltem
/// Cover lässt sich mit ffmpeg nicht erzeugen (die Reihenfolge deckt der
/// Unit-Test `video_uses_capital_v_to_skip_cover` ab).
fn make_clip_with_cover(dir: &Path) -> PathBuf {
    let cover = dir.join("cover.jpg");
    run(Command::new("ffmpeg").args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "color=c=red:size=64x64",
        "-frames:v",
        "1",
        cover.to_str().unwrap(),
    ]));
    let clip = dir.join("with-cover.mp4");
    run(Command::new("ffmpeg").args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-i",
        cover.to_str().unwrap(),
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=25:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=2",
        "-map",
        "0:v",
        "-map",
        "1:v",
        "-map",
        "2:a",
        "-c:v:0",
        "mjpeg",
        "-disposition:v:0",
        "attached_pic",
        "-c:v:1",
        "mpeg4",
        "-c:a",
        "aac",
        clip.to_str().unwrap(),
    ]));
    clip
}

/// Mit Coverbild im Original entsteht genau ein Videostream, nämlich das Hauptvideo (`0:V:0`).
#[tokio::test]
async fn cover_art_not_used_as_video() {
    if !have_ffmpeg(&["libx265", "aac", "mov_text"]) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip_with_cover(dir.path());
    let streams = probe_output(&clip);
    assert!(
        streams.iter().any(|s| s.0 == "video" && s.1 == "mjpeg"),
        "Coverbild fehlt im Original: {streams:?}"
    );
    let probe = probe_file(&clip).await;
    assert_eq!(probe.video_codec, "mpeg4");

    let mut profiles = profiles();
    for name in ["hevc-x265", "remux"] {
        let profile = profiles.remove(name).unwrap_or(Backend::Remux);
        let workdir = dir.path().join(name);
        std::fs::create_dir(&workdir).unwrap();
        let p = plan(
            &profile,
            &probe,
            &EncoderConfig::default(),
            &PlanIo {
                input: clip.clone(),
                workdir,
            },
        )
        .unwrap();
        execute_plan(
            &TokioProcessRunner::new(ToolPaths::default()),
            &p,
            &mut |_| {},
            &CancelToken::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"));

        let out = probe_output(&p.output);
        let videos: Vec<_> = out.iter().filter(|s| s.0 == "video").collect();
        assert_eq!(videos.len(), 1, "{name}: {out:?}");
        let expect = if name == "remux" { "mpeg4" } else { "hevc" };
        assert_eq!(videos[0].1, expect, "{name}");
        assert_eq!(out.iter().filter(|s| s.0 == "audio").count(), 1, "{name}");
    }
}
