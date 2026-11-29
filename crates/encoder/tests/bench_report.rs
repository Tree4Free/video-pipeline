//! Snapshot des Markdown-Berichts von `vp-encoder bench`.
//! Neu schreiben: `UPDATE_SNAPSHOTS=1 cargo test -p vp-encoder --test bench_report`.

use std::path::PathBuf;

use vp_encoder::bench::{BenchReport, HostInfo, Library, RunResult, StorageResult, VideoResult};

fn video(name: &str, out: Option<u64>, vmaf: Option<f64>) -> VideoResult {
    VideoResult {
        name: name.into(),
        duration_s: 600.0,
        frames: Some(15_000),
        source_bytes: 900 * 1024 * 1024,
        output_bytes: out,
        encode_s: out.map(|_| 120.0),
        vmaf_min: vmaf,
        vmaf_mean: vmaf.map(|v| v + 2.0),
        error: out
            .is_none()
            .then(|| "encode_failed: ffmpeg exit 1".to_string()),
    }
}

fn run(variant: &str, profile: &str, jobs: u32, wall_s: f64, vmaf: Option<f64>) -> RunResult {
    RunResult {
        variant: variant.into(),
        profile: profile.into(),
        tool: "svtav1-essential".into(),
        parallel_jobs: jobs,
        wall_s,
        videos: vec![
            video("a.mkv", Some(300 * 1024 * 1024), vmaf),
            video("b.mp4", Some(250 * 1024 * 1024), vmaf),
        ],
    }
}

fn report() -> BenchReport {
    let mut failing = run("svt-fast", "av1-svt-essential", 2, 400.0, None);
    failing.videos.push(video("broken.avi", None, None));
    BenchReport {
        date: "2026-12-01".into(),
        host: HostInfo {
            hostname: "mac-mini".into(),
            cpu: "Apple M6".into(),
            cores: 12,
        },
        ffmpeg: Some("7.1".into()),
        svtav1: Some("SVT-AV1-Essential v3.0".into()),
        xav: None,
        library: Library {
            videos: 10_000,
            avg_duration_s: 900.0,
        },
        video_count: 3,
        vmaf_available: true,
        runs: vec![
            run("svt-slow", "av1-svt-essential", 1, 1200.0, Some(94.5)),
            run("svt-slow", "av1-svt-essential", 2, 700.0, Some(94.5)),
            failing,
        ],
        storage: Some(StorageResult {
            path: "/Volumes/media".into(),
            bytes: 2 * 900 * 1024 * 1024,
            write_mb_s: Some(110.25),
            read_mb_s: None,
        }),
    }
}

#[test]
fn markdown_report_matches_snapshot() {
    let actual = report().to_markdown();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/bench-report.snap");
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(&path, &actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (UPDATE_SNAPSHOTS=1 zum Anlegen)", path.display()));
    assert_eq!(actual, expected);
}

#[test]
fn markdown_notes_missing_vmaf() {
    let mut r = report();
    r.vmaf_available = false;
    for run in &mut r.runs {
        for v in &mut run.videos {
            v.vmaf_min = None;
            v.vmaf_mean = None;
        }
    }
    let md = r.to_markdown();
    assert!(md.contains("VMAF: n/a"), "{md}");
}

#[test]
fn json_report_contains_runs() {
    let json: serde_json::Value = serde_json::from_str(&report().to_json().unwrap()).unwrap();
    assert_eq!(json["runs"].as_array().unwrap().len(), 3);
    assert_eq!(json["host"]["cpu"], "Apple M6");
}
