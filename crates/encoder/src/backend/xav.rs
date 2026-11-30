//! `xav`: chunk-parallel AV1 encoding in one program (scene detection, decoding via
//! FFMS2, encoding, concatenation) into an MKV, followed by a remux to the target
//! container with audio/subtitles from the original (Design-Doc 6.3, `docs/encoder/xav.md`).

use super::{BackendBuild, BackendContext, EncoderBackend, mismatch, mux_step, path_arg};
use crate::config::Backend;
use crate::plan::{PlanError, ProcessSpec, ProgressSource, Requirements, Step, Tool};
use vp_common::generated::{
    EncoderConfigXavProfileTargetQuality as TargetQuality,
    EncoderConfigXavProfileTargetQualityMetric as TqMetric,
    EncoderConfigXavProfileWorkers as Workers,
};

pub struct XavBackend;

/// Value range xav associates with a metric (`-t`: below 8 Butteraugli, 8–10 CVVDP, above 10
/// SSIMULACRA2), half width of the accepted score window and decimals for formatting.
struct MetricRange {
    lo: f64,
    hi: f64,
    half_width: f64,
    decimals: usize,
}

fn metric_range(metric: TqMetric) -> MetricRange {
    match metric {
        TqMetric::Butteraugli => MetricRange {
            lo: 0.0,
            hi: 8.0,
            half_width: 0.04,
            decimals: 3,
        },
        TqMetric::Cvvdp => MetricRange {
            lo: 8.0,
            hi: 10.0,
            half_width: 0.0005,
            decimals: 4,
        },
        TqMetric::Ssimulacra2 => MetricRange {
            lo: 10.0,
            hi: 100.0,
            half_width: 1.0,
            decimals: 2,
        },
    }
}

/// Builds the `-t` value, e.g. `79.00-81.00`. xav takes a range and uses its middle as the
/// target. The target must lie in the metric's value range, otherwise xav would silently pick
/// another metric.
fn tq_range(tq: &TargetQuality) -> Result<String, PlanError> {
    let r = metric_range(tq.metric);
    let t = tq.target;
    if !(t > r.lo && t < r.hi) {
        return Err(PlanError::InvalidProfile(format!(
            "target_quality: Ziel {t} liegt für `{}` nicht im Wertebereich von xav ({}–{})",
            tq.metric, r.lo, r.hi
        )));
    }
    Ok(format!(
        "{:.d$}-{:.d$}",
        t - r.half_width,
        t + r.half_width,
        d = r.decimals
    ))
}

impl EncoderBackend for XavBackend {
    fn id(&self) -> &'static str {
        "xav"
    }

    fn requirements(&self, profile: &Backend) -> Result<Requirements, PlanError> {
        match profile {
            Backend::Xav(_) => Ok(Requirements::default().tool(Tool::Xav).tool(Tool::Ffmpeg)),
            other => Err(mismatch(self.id(), other)),
        }
    }

    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError> {
        let Backend::Xav(x) = ctx.profile else {
            return Err(mismatch(self.id(), ctx.profile));
        };
        // xav writes MKV (or WebM with SVT-AV1); MKV is the documented default.
        let video = ctx.io.workdir.join("video.mkv");

        let mut args: Vec<String> = Vec::new();
        // `workers: auto` = xav default (1 worker); the profile has to set a number for more.
        if let Workers::Integer(n) = &x.workers {
            args.extend(["-w".into(), n.to_string()]);
        }
        if let Some(tq) = &x.target_quality {
            args.extend(["-t".into(), tq_range(tq)?]);
        }
        args.push(path_arg(&ctx.io.input));
        args.push(path_arg(&video));

        let encode = Step {
            label: "encode".into(),
            pipeline: vec![ProcessSpec::new(Tool::Xav, args)],
            // xav draws an interactive TUI (cursor movement, no stable line format), so
            // there is nothing to parse; the step only reports its end.
            progress: ProgressSource::None,
            weight: 0.95,
        };
        Ok(BackendBuild {
            steps: vec![encode, mux_step(ctx, &video)],
            video_codec: "av1".into(),
            warnings: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::config::{Backend, EncoderConfig};
    use crate::plan::{PlanError, PlanIo, Tool, plan};
    use crate::probe_ext::testing::{audio, probe, sub};
    use vp_common::probe::{ProbeInfo, SubtitleKind};

    fn io() -> PlanIo {
        PlanIo {
            input: "/data/work/01J/original.mkv".into(),
            workdir: "/var/lib/vp/encoder/01J".into(),
        }
    }

    fn xav(json: serde_json::Value) -> Backend {
        Backend::Xav(serde_json::from_value(json).unwrap())
    }

    fn h264() -> ProbeInfo {
        ProbeInfo {
            video_codec: "h264".into(),
            fps: Some(30.0),
            duration_s: 60.0,
            bitrate: Some(5_000_000),
            ..probe()
        }
    }

    fn lines(backend: &Backend, probe: &ProbeInfo) -> Vec<String> {
        plan(backend, probe, &EncoderConfig::default(), &io())
            .unwrap()
            .command_lines()
    }

    const ENCODE: &str = "xav /data/work/01J/original.mkv /var/lib/vp/encoder/01J/video.mkv";

    #[test]
    fn default_profile() {
        let l = lines(&xav(serde_json::json!({"tool": "xav"})), &h264());
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], ENCODE);
        assert_eq!(
            l[1],
            "ffmpeg -hide_banner -nostdin -y -loglevel error -nostats -progress pipe:1 \
             -i /var/lib/vp/encoder/01J/video.mkv -i /data/work/01J/original.mkv \
             -map 0:v:0 -map_metadata 1 -map_chapters 1 -c:v copy -movflags +faststart \
             /var/lib/vp/encoder/01J/out.mp4"
        );
    }

    #[test]
    fn explicit_workers() {
        let l = lines(
            &xav(serde_json::json!({"tool": "xav", "workers": 4})),
            &h264(),
        );
        assert_eq!(
            l[0],
            "xav -w 4 /data/work/01J/original.mkv /var/lib/vp/encoder/01J/video.mkv"
        );
    }

    #[test]
    fn target_quality_windows() {
        for (metric, target, want) in [
            ("ssimulacra2", 80.0, "-t 79.00-81.00"),
            ("cvvdp", 9.9, "-t 9.8995-9.9005"),
            ("butteraugli", 1.04, "-t 1.000-1.080"),
        ] {
            let b = xav(serde_json::json!({
                "tool": "xav", "workers": 2,
                "target_quality": {"metric": metric, "target": target}
            }));
            let l = lines(&b, &h264());
            assert_eq!(
                l[0],
                format!(
                    "xav -w 2 {want} /data/work/01J/original.mkv /var/lib/vp/encoder/01J/video.mkv"
                ),
                "{metric}"
            );
        }
    }

    #[test]
    fn target_outside_metric_range_is_rejected() {
        // 80 would make xav use SSIMULACRA2, not CVVDP.
        let b = xav(serde_json::json!({
            "tool": "xav", "target_quality": {"metric": "cvvdp", "target": 80.0}
        }));
        let err = plan(&b, &h264(), &EncoderConfig::default(), &io()).unwrap_err();
        assert!(matches!(err, PlanError::InvalidProfile(m) if m.contains("cvvdp")));
    }

    #[test]
    fn mux_maps_audio_and_text_subtitles_from_original() {
        let mut p = h264();
        p.audio_streams = vec![audio("aac", 2), audio("aac", 2)];
        p.subtitle_streams = vec![sub("subrip", SubtitleKind::Text)];
        let l = lines(&xav(serde_json::json!({"tool": "xav"})), &p);
        assert_eq!(
            l[1],
            "ffmpeg -hide_banner -nostdin -y -loglevel error -nostats -progress pipe:1 \
             -i /var/lib/vp/encoder/01J/video.mkv -i /data/work/01J/original.mkv \
             -map 0:v:0 -map 1:a:0 -map 1:a:1 -map 1:s:0 -map_metadata 1 -map_chapters 1 \
             -c:v copy -c:a:0 copy -c:a:1 copy -c:s:0 mov_text -movflags +faststart \
             /var/lib/vp/encoder/01J/out.mp4"
        );
    }

    #[test]
    fn requirements_and_progress() {
        let p = plan(
            &xav(serde_json::json!({"tool": "xav"})),
            &h264(),
            &EncoderConfig::default(),
            &io(),
        )
        .unwrap();
        assert_eq!(p.backend, "xav");
        assert_eq!(p.video_codec, "av1");
        let tools: Vec<_> = p.requirements.tools.iter().copied().collect();
        assert_eq!(tools, [Tool::Ffmpeg, Tool::Xav]);
        assert_eq!(p.steps[0].progress, crate::plan::ProgressSource::None);
    }
}
