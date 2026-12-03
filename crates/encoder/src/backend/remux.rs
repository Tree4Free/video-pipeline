//! `remux`: Video unverändert kopieren, Container-Regeln aus 6.5 anwenden.
//! Nur für ein explizit konfiguriertes Remux-Profil (`tool: remux`).

use super::{BackendBuild, BackendContext, EncoderBackend, ffmpeg_prelude, mismatch, path_arg};
use crate::config::Backend;
use crate::mapping::{MuxInputs, main_video_spec, output_args};
use crate::plan::{
    PlanError, ProcessSpec, ProgressChannel, ProgressSource, Requirements, Step, Tool,
};

pub struct RemuxBackend;

impl EncoderBackend for RemuxBackend {
    fn id(&self) -> &'static str {
        "remux"
    }

    fn requirements(&self, profile: &Backend) -> Result<Requirements, PlanError> {
        match profile {
            Backend::Remux => Ok(Requirements::default().tool(Tool::Ffmpeg)),
            other => Err(mismatch(self.id(), other)),
        }
    }

    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError> {
        if !matches!(ctx.profile, Backend::Remux) {
            return Err(mismatch(self.id(), ctx.profile));
        }
        let video_codec = ctx.probe.video_codec.clone();
        let copy = ["-c:v".to_string(), "copy".to_string()];

        let mut args = ffmpeg_prelude(Some(ProgressChannel::Stdout));
        args.extend(["-i".into(), path_arg(&ctx.io.input)]);
        args.extend(output_args(
            ctx.stream_map,
            &MuxInputs {
                video: main_video_spec(0),
                original_input: 0,
                video_codec_args: &copy,
                output_codec: &video_codec,
                tag: None,
            },
            ctx.output,
        ));

        Ok(BackendBuild {
            steps: vec![Step {
                label: "remux".into(),
                pipeline: vec![ProcessSpec::new(Tool::Ffmpeg, args)],
                progress: ProgressSource::FfmpegProgress {
                    process: 0,
                    duration_s: Some(ctx.probe.duration_s),
                    channel: ProgressChannel::Stdout,
                },
                weight: 1.0,
            }],
            video_codec,
            warnings: Vec::new(),
        })
    }
}
