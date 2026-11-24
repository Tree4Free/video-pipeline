//! `remux`: Video unverändert kopieren, Container-Regeln aus 6.5 anwenden.
//! Wird auch bei `skip_if_already_efficient` verwendet.

use super::{BackendBuild, BackendContext, EncoderBackend, ffmpeg_prelude, mismatch, path_arg};
use crate::mapping::{MuxInputs, output_args};
use crate::plan::{PlanError, ProcessSpec, ProgressSource, Requirements, Step, Tool};
use crate::profile::EncoderProfile;

pub struct RemuxBackend;

impl EncoderBackend for RemuxBackend {
    fn id(&self) -> &'static str {
        "remux"
    }

    fn requirements(&self, profile: &EncoderProfile) -> Result<Requirements, PlanError> {
        match profile {
            EncoderProfile::Remux => Ok(Requirements::default().tool(Tool::Ffmpeg)),
            other => Err(mismatch(self.id(), other)),
        }
    }

    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError> {
        if !matches!(ctx.profile, EncoderProfile::Remux) {
            return Err(mismatch(self.id(), ctx.profile));
        }
        let video_codec = ctx
            .probe
            .streams
            .iter()
            .find(|s| s.index == ctx.stream_map.video_index)
            .map(|s| s.codec_name.clone())
            .unwrap_or_default();
        let copy = ["-c:v".to_string(), "copy".to_string()];

        let mut args = ffmpeg_prelude(true);
        args.extend(["-i".into(), path_arg(&ctx.io.input)]);
        args.extend(output_args(
            ctx.stream_map,
            &MuxInputs {
                video: format!("0:{}", ctx.stream_map.video_index),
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
                    duration_s: ctx.probe.duration_s,
                },
                weight: 1.0,
            }],
            video_codec,
        })
    }
}
