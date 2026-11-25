//! Snapshot-Tests der erzeugten Kommandozeilen für jedes Profil aus Design-Doc 6.4.
//!
//! Snapshots liegen unter `tests/snapshots/*.snap`. Nach einer gewollten
//! Änderung neu schreiben mit `UPDATE_SNAPSHOTS=1 cargo test -p vp-encoder --test snapshots`
//! und den Diff im Review prüfen.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use vp_encoder::plan::{EncodePlan, PlanIo, ProgressSource};
use vp_encoder::probe::ProbeInfo;
use vp_encoder::profile::{EncoderConfig, EncoderProfile, ImageSubtitlePolicy};
use vp_encoder::{PlanError, plan};

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn profiles() -> BTreeMap<String, EncoderProfile> {
    serde_json::from_str(&fixture("profiles.json")).unwrap()
}

fn probe(name: &str) -> ProbeInfo {
    serde_json::from_str(&fixture(name)).unwrap()
}

fn io() -> PlanIo {
    PlanIo {
        input: "/data/work/01JABCDEF/original.mkv".into(),
        workdir: "/var/lib/vp/encoder/01JABCDEF".into(),
    }
}

/// Bricht eine Kommandozeile vor jeder Option um, damit Diffs lesbar bleiben.
fn wrap(cmd: &str) -> String {
    let mut out = String::new();
    for (i, token) in cmd.split(' ').enumerate() {
        let is_option = token.starts_with('-')
            && token
                .trim_start_matches('-')
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic());
        if i > 0 {
            out.push_str(if is_option || token == "|" {
                " \\\n      "
            } else {
                " "
            });
        }
        out.push_str(token);
    }
    out
}

fn render(name: &str, plan: &EncodePlan) -> String {
    let mut s = String::new();
    writeln!(s, "profile: {name}").unwrap();
    writeln!(s, "backend: {}", plan.backend).unwrap();
    writeln!(s, "mode: {:?}", plan.mode).unwrap();
    writeln!(s, "container: {:?}", plan.container).unwrap();
    writeln!(s, "video_codec: {}", plan.video_codec).unwrap();
    writeln!(s, "output: {}", plan.output.display()).unwrap();
    for sidecar in &plan.sidecars {
        writeln!(s, "sidecar: {}", sidecar.display()).unwrap();
    }
    writeln!(s, "steps:").unwrap();
    for (step, line) in plan.steps.iter().zip(plan.command_lines()) {
        let progress = match &step.progress {
            ProgressSource::None => "none".to_string(),
            ProgressSource::FfmpegProgress { process, .. } => format!("ffmpeg@{process}"),
            ProgressSource::SvtAv1 {
                process,
                total_frames,
            } => format!("svtav1@{process} total_frames={total_frames:?}"),
        };
        writeln!(
            s,
            "  - {} (weight {}, progress {progress})",
            step.label, step.weight
        )
        .unwrap();
        writeln!(s, "    {}", wrap(&line)).unwrap();
    }
    writeln!(s, "warnings:").unwrap();
    for w in &plan.warnings {
        let code = serde_json::to_value(w).unwrap()["code"]
            .as_str()
            .unwrap()
            .to_string();
        writeln!(s, "  - {code}: {w}").unwrap();
    }
    let req = &plan.requirements;
    writeln!(
        s,
        "requirements: tools={:?} ffmpeg_encoders={:?}",
        req.tools.iter().map(|t| t.name()).collect::<Vec<_>>(),
        req.ffmpeg_encoders
    )
    .unwrap();
    s
}

fn assert_snapshot(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("{name}.snap"));
    let update = std::env::var_os("UPDATE_SNAPSHOTS").is_some();
    match std::fs::read_to_string(&path) {
        Ok(expected) if !update => {
            assert!(
                expected == actual,
                "Snapshot {name} weicht ab.\n--- erwartet ({})\n{expected}\n--- tatsächlich\n{actual}\n\
                 Gewollt? Dann mit UPDATE_SNAPSHOTS=1 neu schreiben.",
                path.display()
            );
        }
        _ => {
            assert!(
                update || std::env::var_os("CI").is_none(),
                "Snapshot {} fehlt (in CI wird er nicht angelegt)",
                path.display()
            );
            std::fs::write(&path, actual).unwrap();
        }
    }
}

#[test]
fn every_design_doc_profile() {
    let probe = probe("probe-h264-mkv.json");
    let config = EncoderConfig::default();
    for (name, profile) in profiles() {
        match plan(&profile, &probe, &config, &io()) {
            Ok(p) => assert_snapshot(&name, &render(&name, &p)),
            Err(PlanError::UnsupportedTool("xav")) => assert_eq!(name, "av1-xav"),
            Err(e) => panic!("{name}: {e}"),
        }
    }
}

#[test]
fn already_efficient_hevc_is_remuxed() {
    let profiles = profiles();
    let p = plan(
        &profiles["av1-svt-essential"],
        &probe("probe-hevc-efficient.json"),
        &EncoderConfig::default(),
        &io(),
    )
    .unwrap();
    assert_snapshot("skip-already-efficient", &render("av1-svt-essential", &p));
}

#[test]
fn mkv_fallback() {
    let config = EncoderConfig {
        mkv_fallback: true,
        ..Default::default()
    };
    let p = plan(
        &profiles()["av1-svt-essential"],
        &probe("probe-h264-mkv.json"),
        &config,
        &io(),
    )
    .unwrap();
    assert_snapshot("mkv-fallback", &render("av1-svt-essential", &p));
}

#[test]
fn image_subtitle_sidecar() {
    let config = EncoderConfig {
        image_subtitles: ImageSubtitlePolicy::Sidecar,
        ..Default::default()
    };
    let p = plan(
        &profiles()["hevc-x265"],
        &probe("probe-h264-mkv.json"),
        &config,
        &io(),
    )
    .unwrap();
    assert_snapshot("image-subtitle-sidecar", &render("hevc-x265", &p));
}

#[test]
fn remux_profile() {
    let p = plan(
        &EncoderProfile::Remux,
        &probe("probe-h264-mkv.json"),
        &EncoderConfig::default(),
        &io(),
    )
    .unwrap();
    assert_snapshot("remux", &render("remux", &p));
}
