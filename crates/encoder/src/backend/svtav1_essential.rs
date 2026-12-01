//! `svtav1-essential`: `ffmpeg` dekodiert nach y4m, `SvtAv1EncApp` kodiert nach
//! IVF, danach Remux mit Audio/Untertiteln aus dem Original (Design-Doc 6.3).

use super::{
    BackendBuild, BackendContext, EncoderBackend, ffmpeg_prelude, mismatch, mux_step, path_arg,
};
use crate::config::Backend;
use crate::mapping::main_video_spec;
use crate::plan::{
    PlanError, PlanWarning, ProcessSpec, ProgressChannel, ProgressSource, Requirements, Step, Tool,
};
use crate::svt_color;

/// Pixelformat der Pipe (Essential erzwingt 10 Bit; das Schema kennt dafür keine Einstellung).
const PIX_FMT: &str = "yuv420p10le";

pub struct SvtAv1EssentialBackend;

impl EncoderBackend for SvtAv1EssentialBackend {
    fn id(&self) -> &'static str {
        "svtav1-essential"
    }

    fn requirements(&self, profile: &Backend) -> Result<Requirements, PlanError> {
        match profile {
            Backend::SvtAv1Essential(_) => Ok(Requirements::default()
                .tool(Tool::Ffmpeg)
                .tool(Tool::SvtAv1EncApp)),
            other => Err(mismatch(self.id(), other)),
        }
    }

    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError> {
        let Backend::SvtAv1Essential(s) = ctx.profile else {
            return Err(mismatch(self.id(), ctx.profile));
        };
        let ivf = ctx.io.workdir.join("video.ivf");
        let input = path_arg(&ctx.io.input);

        let mut warnings = Vec::new();
        let mut decode = ffmpeg_prelude(Some(ProgressChannel::Stderr));
        decode.extend(["-i".into(), input, "-map".into(), main_video_spec(0)]);
        // y4m/IVF carry one constant frame rate only. Variable frame rate sources
        // (`vfr`, heuristic: r_frame_rate != avg_frame_rate, so telecined material
        // matches too) are resampled to the average rate; duration and audio sync stay.
        match (ctx.probe.vfr, ctx.probe.fps) {
            (Some(true), Some(fps)) if fps > 0.0 => {
                decode.extend(["-fps_mode".into(), "cfr".into(), "-r".into(), fps_arg(fps)]);
                warnings.push(PlanWarning::VfrConvertedToCfr { fps });
            }
            (Some(true), _) => {
                tracing::warn!("variable frame rate source without known fps, not converted");
            }
            _ => {}
        }
        decode.extend([
            "-pix_fmt".into(),
            PIX_FMT.into(),
            "-f".into(),
            "yuv4mpegpipe".into(),
            "-strict".into(),
            "-1".into(),
            "-".into(),
        ]);

        let mut svt: Vec<String> = vec!["-i".into(), "stdin".into()];
        svt.extend(["--speed".into(), s.speed.to_string()]);
        svt.extend(["--quality".into(), s.quality.to_string()]);
        if let Some(preset) = s.preset {
            svt.extend(["--preset".into(), preset.to_string()]);
        }
        if let Some(crf) = s.crf {
            svt.extend(["--crf".into(), crf.to_string()]);
        }
        svt.extend(["--scd".into(), u8::from(s.scd).to_string()]);
        svt.extend(svt_color::svt_color_args(ctx.probe));
        warnings.extend(svt_color::hdr_warnings(ctx.probe));
        svt.extend(["-b".into(), path_arg(&ivf)]);

        let encode = Step {
            label: "encode".into(),
            pipeline: vec![
                ProcessSpec::new(Tool::Ffmpeg, decode),
                ProcessSpec::new(Tool::SvtAv1EncApp, svt),
            ],
            // SvtAv1EncApp reports only the first frames when fed via stdin, so
            // progress comes from the decoding ffmpeg (stderr; stdout carries y4m).
            progress: ProgressSource::FfmpegProgress {
                process: 0,
                duration_s: Some(ctx.probe.duration_s),
                channel: ProgressChannel::Stderr,
            },
            weight: 0.95,
        };

        let mux = mux_step(ctx, &ivf);

        Ok(BackendBuild {
            steps: vec![encode, mux],
            video_codec: "av1".into(),
            warnings,
        })
    }
}

/// Frame rate for `-r`: six decimals, trailing zeros trimmed (`29.97`, `25`).
fn fps_arg(fps: f64) -> String {
    let s = format!("{fps:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Backend, EncoderConfig};
    use crate::plan::{PlanIo, plan};
    use crate::probe_ext::testing::probe;
    use vp_common::probe::{ColorInfo, ProbeInfo};

    fn profile() -> Backend {
        Backend::SvtAv1Essential(
            serde_json::from_value(serde_json::json!({
                "tool": "svtav1-essential", "speed": "slow", "quality": "medium"
            }))
            .unwrap(),
        )
    }

    fn io() -> PlanIo {
        PlanIo {
            input: "/data/work/01J/original.mkv".into(),
            workdir: "/var/lib/vp/encoder/01J".into(),
        }
    }

    fn lines(p: &ProbeInfo) -> (Vec<String>, Vec<PlanWarning>) {
        let plan = plan(&profile(), p, &EncoderConfig::default(), &io()).unwrap();
        (plan.command_lines(), plan.warnings)
    }

    #[test]
    fn decode_reports_progress_on_stderr() {
        let p = probe();
        let plan = plan(&profile(), &p, &EncoderConfig::default(), &io()).unwrap();
        let encode = &plan.steps[0];
        let decode = &encode.pipeline[0];
        assert!(
            decode
                .args
                .windows(3)
                .any(|w| w == ["-nostats", "-progress", "pipe:2"]),
            "{:?}",
            decode.args
        );
        assert_eq!(
            encode.progress,
            ProgressSource::FfmpegProgress {
                process: 0,
                duration_s: Some(p.duration_s),
                channel: ProgressChannel::Stderr,
            }
        );
        assert_eq!(encode.weight, 0.95);
    }

    #[test]
    fn fps_formatting() {
        assert_eq!(fps_arg(29.97), "29.97");
        assert_eq!(fps_arg(25.0), "25");
        assert_eq!(fps_arg(30000.0 / 1001.0), "29.97003");
    }

    #[test]
    fn vfr_adds_cfr_args_and_warning() {
        let p = ProbeInfo {
            fps: Some(29.97),
            vfr: Some(true),
            ..probe()
        };
        let (cmd, warnings) = lines(&p);
        assert!(
            cmd[0].contains("-map 0:V:0 -fps_mode cfr -r 29.97 -pix_fmt yuv420p10le"),
            "{}",
            cmd[0]
        );
        assert_eq!(
            warnings,
            vec![PlanWarning::VfrConvertedToCfr { fps: 29.97 }]
        );
    }

    #[test]
    fn cfr_and_unknown_stay_untouched() {
        for vfr in [None, Some(false)] {
            let (cmd, warnings) = lines(&ProbeInfo { vfr, ..probe() });
            assert!(!cmd[0].contains("-fps_mode"), "{}", cmd[0]);
            assert!(warnings.is_empty());
        }
    }

    #[test]
    fn vfr_without_fps_is_not_converted() {
        let (cmd, warnings) = lines(&ProbeInfo {
            fps: None,
            vfr: Some(true),
            ..probe()
        });
        assert!(!cmd[0].contains("-fps_mode"));
        assert!(warnings.is_empty());
    }

    #[test]
    fn color_args_follow_scd_in_svt_process() {
        let p = ProbeInfo {
            color: Some(ColorInfo {
                primaries: Some("bt709".into()),
                transfer: Some("bt709".into()),
                matrix: Some("bt709".into()),
                range: Some("tv".into()),
            }),
            ..probe()
        };
        let (cmd, _) = lines(&p);
        assert!(
            cmd[0].contains(
                "--scd 1 --color-primaries 1 --transfer-characteristics 1 \
                 --matrix-coefficients 1 --color-range 0 -b "
            ),
            "{}",
            cmd[0]
        );
    }
}
