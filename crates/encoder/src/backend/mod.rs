//! Encoder-Backends: je `tool` eines Profils eine Implementierung von
//! [`EncoderBackend`], die die Prozessschritte für einen Job erzeugt.
//!
//! Die gemeinsamen Container-Regeln (Stream-Mapping, Audio, Untertitel,
//! `hvc1`, `faststart`) liegen in [`crate::mapping`]; Backends liefern nur die
//! Videoeinstellungen und die Prozessstruktur. Weitere Backends (z. B. `xav`,
//! Issue #33) implementieren dasselbe Trait.

mod ffmpeg;
mod remux;
mod svtav1_essential;

use std::path::Path;

pub use ffmpeg::FfmpegBackend;
pub use remux::RemuxBackend;
pub use svtav1_essential::SvtAv1EssentialBackend;

use crate::mapping::StreamMap;
use crate::plan::{PlanError, PlanIo, Requirements, Step};
use crate::probe::ProbeInfo;
use crate::profile::{EncoderConfig, EncoderProfile};

/// Alles, was ein Backend zum Planen braucht.
pub struct BackendContext<'a> {
    pub profile: &'a EncoderProfile,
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
}

/// Ein Encoder-Backend (`svtav1-essential`, `ffmpeg`, `remux`, später `xav`).
pub trait EncoderBackend: Send + Sync {
    /// Wert von `tool` im Profil.
    fn id(&self) -> &'static str;

    /// Werkzeuge und FFmpeg-Encoder, die das Profil auf dieser Maschine braucht
    /// (ohne die von der Quelle abhängigen Audio-/Untertitel-Encoder).
    fn requirements(&self, profile: &EncoderProfile) -> Result<Requirements, PlanError>;

    /// Erzeugt die Prozessschritte. Führt nichts aus.
    fn build(&self, ctx: &BackendContext<'_>) -> Result<BackendBuild, PlanError>;
}

/// Wählt das Backend für ein Profil.
pub fn backend_for(profile: &EncoderProfile) -> Result<&'static dyn EncoderBackend, PlanError> {
    match profile {
        EncoderProfile::SvtAv1Essential(_) => Ok(&SvtAv1EssentialBackend),
        EncoderProfile::Ffmpeg(_) => Ok(&FfmpegBackend),
        EncoderProfile::Remux => Ok(&RemuxBackend),
        EncoderProfile::Xav {} => Err(PlanError::UnsupportedTool("xav")),
    }
}

/// Gemeinsamer Anfang jedes FFmpeg-Aufrufs. Mit `progress` schreibt FFmpeg
/// maschinenlesbaren Fortschritt auf stdout (`-progress pipe:1`).
pub fn ffmpeg_prelude(progress: bool) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-y", "-loglevel", "error"]
        .map(String::from)
        .to_vec();
    if progress {
        a.extend(["-nostats", "-progress", "pipe:1"].map(String::from));
    }
    a
}

fn mismatch(backend: &str, profile: &EncoderProfile) -> PlanError {
    PlanError::InvalidProfile(format!(
        "Backend `{backend}` erhielt Profil mit tool `{}`",
        profile.tool_name()
    ))
}

fn path_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}
