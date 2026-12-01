//! `ffmpeg`: ein Encoder direkt in FFmpeg (`libsvtav1`, `libx265`,
//! `hevc_videotoolbox`, `hevc_qsv`), Audio/Untertitel im selben Aufruf.

use super::{BackendBuild, BackendContext, EncoderBackend, ffmpeg_prelude, mismatch, path_arg};
use crate::config::{Backend, FfmpegProfile};
use crate::mapping::{MuxInputs, codec_of_encoder, main_video_spec, output_args};
use crate::plan::{
    PlanError, ProcessSpec, ProgressChannel, ProgressSource, Requirements, Step, Tool,
};

pub struct FfmpegBackend;

fn settings<'a>(
    backend: &FfmpegBackend,
    profile: &'a Backend,
) -> Result<&'a FfmpegProfile, PlanError> {
    match profile {
        Backend::Ffmpeg(s) => Ok(s),
        other => Err(mismatch(backend.id(), other)),
    }
}

/// Videoeinstellungen in FFmpeg-Syntax.
fn video_codec_args(s: &FfmpegProfile) -> Vec<String> {
    let mut a = vec!["-c:v".to_string(), s.vcodec.to_string()];
    if let Some(preset) = &s.preset {
        a.extend(["-preset".into(), preset.to_string()]);
    }
    if let Some(crf) = s.crf {
        a.extend(["-crf".into(), crf.to_string()]);
    }
    if let Some(q) = &s.quality {
        a.extend(["-q:v".into(), q.to_string()]);
    }
    if let Some(gq) = s.global_quality {
        a.extend(["-global_quality".into(), gq.to_string()]);
    }
    if let Some(pix_fmt) = &s.pix_fmt {
        a.extend(["-pix_fmt".into(), pix_fmt.to_string()]);
    }
    a
}

impl EncoderBackend for FfmpegBackend {
    fn id(&self) -> &'static str {
        "ffmpeg"
    }

    fn requirements(&self, profile: &Backend) -> Result<Requirements, PlanError> {
        let s = settings(self, profile)?;
        Ok(Requirements::default().encoder(s.vcodec.to_string()))
    }

    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError> {
        let s = settings(self, ctx.profile)?;
        let video_codec = codec_of_encoder(&s.vcodec);
        let codec_args = video_codec_args(s);

        let mut args = ffmpeg_prelude(Some(ProgressChannel::Stdout));
        args.extend(["-i".into(), path_arg(&ctx.io.input)]);
        args.extend(output_args(
            ctx.stream_map,
            &MuxInputs {
                video: main_video_spec(0),
                original_input: 0,
                video_codec_args: &codec_args,
                output_codec: &video_codec,
                tag: s.tag.as_ref().map(|t| t.as_str()),
            },
            ctx.output,
        ));

        Ok(BackendBuild {
            steps: vec![Step {
                label: "encode".into(),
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
