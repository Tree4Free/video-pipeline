//! Encoder-Backends: je `tool` eines Profils eine Implementierung von
//! [`EncoderBackend`], die die Prozessschritte für einen Job erzeugt.
//!
//! Die gemeinsamen Container-Regeln (Stream-Mapping, Audio, Untertitel,
//! `hvc1`, `faststart`) liegen in [`crate::mapping`]; Backends liefern nur die
//! Videoeinstellungen und die Prozessstruktur. Weitere Backends implementieren
//! dasselbe Trait.

mod ffmpeg;
mod remux;
mod svtav1_essential;
mod xav;

use std::path::Path;

pub use ffmpeg::FfmpegBackend;
pub use remux::RemuxBackend;
pub use svtav1_essential::SvtAv1EssentialBackend;
pub use xav::XavBackend;

use vp_common::probe::ProbeInfo;

use crate::config::{Backend, EncoderConfig};
use crate::mapping::{MuxInputs, StreamMap, output_args};
use crate::plan::{
    PlanError, PlanIo, PlanWarning, ProcessSpec, ProgressChannel, ProgressSource, Requirements,
    Step, Tool,
};

/// Alles, was ein Backend zum Planen braucht.
pub struct BackendContext<'a> {
    pub profile: &'a Backend,
    pub probe: &'a ProbeInfo,
    pub config: &'a EncoderConfig,
    pub io: &'a PlanIo,
    /// Bereits entschiedene Stream-Auswahl und Zielcontainer.
    pub stream_map: &'a StreamMap,
    /// Ergebnisdatei.
    pub output: &'a Path,
}

/// Ergebnis eines Backends.
#[derive(Debug, Clone, PartialEq)]
pub struct BackendBuild {
    pub steps: Vec<Step>,
    /// Codec des Ergebnisvideos (`av1`, `hevc`, …).
    pub video_codec: String,
    /// Hinweise, die nur das Backend kennt (z. B. verlorene HDR-Metadaten).
    pub warnings: Vec<PlanWarning>,
}

/// Ein Encoder-Backend (`svtav1-essential`, `ffmpeg`, `remux`, `xav`).
pub trait EncoderBackend: Send + Sync {
    /// Wert von `tool` im Profil.
    fn id(&self) -> &'static str;

    /// Werkzeuge und FFmpeg-Encoder, die das Profil auf dieser Maschine braucht
    /// (ohne die von der Quelle abhängigen Audio-/Untertitel-Encoder).
    fn requirements(&self, profile: &Backend) -> Result<Requirements, PlanError>;

    /// Erzeugt die Prozessschritte. Führt nichts aus.
    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError>;
}

/// Wählt das Backend für ein Profil.
pub fn backend_for(profile: &Backend) -> Result<&'static dyn EncoderBackend, PlanError> {
    match profile {
        Backend::SvtAv1Essential(_) => Ok(&SvtAv1EssentialBackend),
        Backend::Ffmpeg(_) => Ok(&FfmpegBackend),
        Backend::Remux => Ok(&RemuxBackend),
        Backend::Xav(_) => Ok(&XavBackend),
    }
}

/// Gemeinsamer Anfang jedes FFmpeg-Aufrufs. Mit `progress` schreibt FFmpeg
/// maschinenlesbaren Fortschritt auf den Kanal (`-progress pipe:1` / `pipe:2`).
pub fn ffmpeg_prelude(progress: Option<ProgressChannel>) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-y", "-loglevel", "error"]
        .map(String::from)
        .to_vec();
    if let Some(channel) = progress {
        a.extend(["-nostats", "-progress", channel.ffmpeg_pipe()].map(String::from));
    }
    a
}

/// Mux-Schritt für Backends, die das Video in eine Zwischendatei kodieren:
/// Video (`-c:v copy`, Eingang 0) plus Audio/Untertitel aus dem Original (Eingang 1)
/// nach `ctx.output` (Design-Doc 6.3).
pub(crate) fn mux_step(ctx: &BackendContext<'_>, video: &Path) -> Step {
    let copy = ["-c:v".to_string(), "copy".to_string()];
    let mut mux = ffmpeg_prelude(Some(ProgressChannel::Stdout));
    mux.extend([
        "-i".into(),
        path_arg(video),
        "-i".into(),
        path_arg(&ctx.io.input),
    ]);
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
    Step {
        label: "mux".into(),
        pipeline: vec![ProcessSpec::new(Tool::Ffmpeg, mux)],
        progress: ProgressSource::FfmpegProgress {
            process: 0,
            duration_s: Some(ctx.probe.duration_s),
            channel: ProgressChannel::Stdout,
        },
        weight: 0.05,
    }
}

fn mismatch(backend: &str, profile: &Backend) -> PlanError {
    PlanError::InvalidProfile(format!(
        "Backend `{backend}` erhielt Profil mit tool `{}`",
        profile.tool_name()
    ))
}

fn path_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}
