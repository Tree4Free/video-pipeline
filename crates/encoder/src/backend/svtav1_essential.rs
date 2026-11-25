//! `svtav1-essential`: `ffmpeg` dekodiert nach y4m, `SvtAv1EncApp` kodiert nach
//! IVF, danach Remux mit Audio/Untertiteln aus dem Original (Design-Doc 6.3).

use super::{BackendBuild, BackendContext, EncoderBackend, ffmpeg_prelude, mismatch, path_arg};
use crate::mapping::{MuxInputs, output_args};
use crate::plan::{PlanError, ProcessSpec, ProgressSource, Requirements, Step, Tool};
use crate::profile::EncoderProfile;

/// Pixelformat der Pipe, wenn das Profil keines angibt (Essential erzwingt 10 Bit).
const DEFAULT_PIX_FMT: &str = "yuv420p10le";

pub struct SvtAv1EssentialBackend;

impl EncoderBackend for SvtAv1EssentialBackend {
    fn id(&self) -> &'static str {
        "svtav1-essential"
    }

    fn requirements(&self, profile: &EncoderProfile) -> Result<Requirements, PlanError> {
        match profile {
            EncoderProfile::SvtAv1Essential(_) => Ok(Requirements::default()
                .tool(Tool::Ffmpeg)
                .tool(Tool::SvtAv1EncApp)),
            other => Err(mismatch(self.id(), other)),
        }
    }

    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError> {
        let EncoderProfile::SvtAv1Essential(s) = ctx.profile else {
            return Err(mismatch(self.id(), ctx.profile));
        };
        let ivf = ctx.io.workdir.join("video.ivf");
        let input = path_arg(&ctx.io.input);

        let mut decode = ffmpeg_prelude(false);
        decode.extend([
            "-i".into(),
            input.clone(),
            "-map".into(),
            format!("0:{}", ctx.stream_map.video_index),
            "-pix_fmt".into(),
            s.pix_fmt.clone().unwrap_or_else(|| DEFAULT_PIX_FMT.into()),
            "-f".into(),
            "yuv4mpegpipe".into(),
            "-strict".into(),
            "-1".into(),
            "-".into(),
        ]);

        let mut svt: Vec<String> = vec!["-i".into(), "stdin".into()];
        if let Some(speed) = &s.speed {
            svt.extend(["--speed".into(), speed.clone()]);
        }
        if let Some(quality) = &s.quality {
            svt.extend(["--quality".into(), quality.clone()]);
        }
        if let Some(preset) = s.preset {
            svt.extend(["--preset".into(), preset.to_string()]);
        }
        if let Some(crf) = s.crf {
            svt.extend(["--crf".into(), crf.to_string()]);
        }
        if let Some(scd) = s.scd {
            svt.extend(["--scd".into(), u8::from(scd).to_string()]);
        }
        svt.extend(s.extra_args.iter().cloned());
        svt.extend(["-b".into(), path_arg(&ivf)]);

        let encode = Step {
            label: "encode".into(),
            pipeline: vec![
                ProcessSpec::new(Tool::Ffmpeg, decode),
                ProcessSpec::new(Tool::SvtAv1EncApp, svt),
            ],
            progress: ProgressSource::SvtAv1 {
                process: 1,
                total_frames: ctx.probe.estimated_frames(),
            },
            weight: 0.95,
        };

        let copy = ["-c:v".to_string(), "copy".to_string()];
        let mut mux = ffmpeg_prelude(true);
        mux.extend(["-i".into(), path_arg(&ivf), "-i".into(), input]);
        mux.extend(output_args(
            ctx.stream_map,
            &MuxInputs {
                video: "0:v:0".into(),
                original_input: 1,
                video_codec_args: &copy,
                output_codec: "av1",
                tag: None,
            },
            ctx.output,
        ));
        let mux = Step {
            label: "mux".into(),
            pipeline: vec![ProcessSpec::new(Tool::Ffmpeg, mux)],
            progress: ProgressSource::FfmpegProgress {
                process: 0,
                duration_s: ctx.probe.duration_s,
            },
            weight: 0.05,
        };

        Ok(BackendBuild {
            steps: vec![encode, mux],
            video_codec: "av1".into(),
        })
    }
}
