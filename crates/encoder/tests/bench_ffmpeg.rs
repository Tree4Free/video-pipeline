//! `vp-encoder bench` mit echtem ffmpeg und libsvtav1 an einem synthetischen Set.
//! Ohne ffmpeg/libsvtav1 übersprungen, außer `VP_REQUIRE_FFMPEG` ist gesetzt.

use std::path::Path;
use std::process::Command;

use vp_encoder::bench::{BenchArgs, run_cli};
use vp_encoder::config::ToolPaths;

fn have_tools() -> bool {
    let run = |bin: &str, args: &[&str]| {
        Command::new(bin)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
    };
    let ok = run("ffprobe", &["-version"]).is_some()
        && run("ffmpeg", &["-hide_banner", "-encoders"])
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("libsvtav1"));
    if !ok {
        assert!(
            std::env::var_os("VP_REQUIRE_FFMPEG").is_none(),
            "ffmpeg/ffprobe/libsvtav1 fehlen, VP_REQUIRE_FFMPEG ist gesetzt"
        );
        eprintln!("ffmpeg/ffprobe/libsvtav1 fehlen – Test übersprungen");
    }
    ok
}

fn make_video(path: &Path, source: &str) {
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(source)
        .args(["-c:v", "mpeg4", "-an"])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "synthetic video {}", path.display());
}

#[tokio::test]
async fn bench_runs_matrix_and_writes_reports() {
    if !have_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let videos = dir.path().join("videos");
    std::fs::create_dir(&videos).unwrap();
    make_video(
        &videos.join("a.mp4"),
        "testsrc=duration=2:size=320x240:rate=25",
    );
    make_video(
        &videos.join("b.mp4"),
        "testsrc2=duration=2:size=320x240:rate=25",
    );
    let matrix = dir.path().join("matrix.toml");
    std::fs::write(
        &matrix,
        r#"
parallel_jobs = [1, 2]
[library]
videos = 1000
avg_duration_s = 600

[[variant]]
name = "mainline-p10"
profile = "av1-svt-mainline"
set = { preset = 10 }
"#,
    )
    .unwrap();
    let out = dir.path().join("report.md");
    let json = dir.path().join("report.json");

    run_cli(
        BenchArgs {
            videos: videos.clone(),
            matrix,
            config: None,
            out: out.clone(),
            json: Some(json.clone()),
            workdir: Some(dir.path().join("work")),
            storage: Some(dir.path().to_path_buf()),
        },
        ToolPaths::default(),
    )
    .await
    .unwrap();

    let md = std::fs::read_to_string(&out).unwrap();
    assert!(md.contains("# Encoder-Benchmark"), "{md}");
    assert!(
        md.contains("| mainline-p10 | av1-svt-mainline | 1 |"),
        "{md}"
    );
    assert!(
        md.contains("| mainline-p10 | av1-svt-mainline | 2 |"),
        "{md}"
    );
    assert!(md.contains("## SMB-Durchsatz"), "{md}");

    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
    let runs = report["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    for run in runs {
        let vids = run["videos"].as_array().unwrap();
        assert_eq!(vids.len(), 2);
        for v in vids {
            assert!(v["error"].is_null(), "{v}");
            assert!(v["output_bytes"].as_u64().unwrap() > 0);
            assert_eq!(v["frames"], 50);
        }
        assert!(run["wall_s"].as_f64().unwrap() > 0.0);
    }
    // Quellvideos bleiben unverändert, nichts bleibt im Arbeitsverzeichnis liegen.
    assert!(videos.join("a.mp4").is_file() && videos.join("b.mp4").is_file());
    assert_eq!(
        std::fs::read_dir(dir.path().join("work")).unwrap().count(),
        0
    );
}
