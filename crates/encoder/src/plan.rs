//! Reine Planungsfunktion: aus Profil, Probe und Konfiguration wird ein
//! [`EncodePlan`] (Prozessliste, Stream-Mapping, Warnungen). Es wird nichts
//! ausgeführt – das übernimmt [`crate::runner`].

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use serde::Serialize;

use vp_common::probe::ProbeInfo;

use crate::backend::{self, BackendContext};
use crate::config::{
    AudioCodecExt, Backend, BackendError, Container, ContainerExt, EncoderConfig, EncoderConfigExt,
};
use crate::mapping::{self, StreamMap};
use crate::probe_ext;

/// Externes Werkzeug. Der Pfad wird erst beim Ausführen über
/// [`crate::config::ToolPaths`] aufgelöst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Ffmpeg,
    SvtAv1EncApp,
    Xav,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::SvtAv1EncApp => "SvtAv1EncApp",
            Self::Xav => "xav",
        }
    }
}

/// Ein Prozessaufruf.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcessSpec {
    pub tool: Tool,
    pub args: Vec<String>,
}

impl ProcessSpec {
    pub fn new(tool: Tool, args: Vec<String>) -> Self {
        Self { tool, args }
    }

    /// Shell-ähnliche Darstellung (für Logs und Snapshot-Tests).
    pub fn command_line(&self) -> String {
        std::iter::once(self.tool.name().to_string())
            .chain(self.args.iter().map(|a| shell_quote(a)))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:+=,@%".contains(c));
    if safe {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// Kanal, auf dem FFmpeg `-progress` schreibt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressChannel {
    Stdout,
    Stderr,
}

impl ProgressChannel {
    /// Wert für `-progress`.
    pub fn ffmpeg_pipe(self) -> &'static str {
        match self {
            Self::Stdout => "pipe:1",
            Self::Stderr => "pipe:2",
        }
    }
}

/// Woher der Fortschritt eines Schritts gelesen wird.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProgressSource {
    /// Kein Fortschritt (nur Ende).
    None,
    /// FFmpeg `-progress` des Prozesses `process`. Auf stdout nur für den
    /// letzten Prozess der Pipe (stdout trägt sonst die Nutzdaten), auf stderr
    /// für jeden.
    FfmpegProgress {
        process: usize,
        duration_s: Option<f64>,
        channel: ProgressChannel,
    },
    /// Fortschrittszeilen von `SvtAv1EncApp` auf stderr.
    SvtAv1 {
        process: usize,
        total_frames: Option<u64>,
    },
}

/// Ein Schritt: ein Prozess oder mehrere per Pipe verbundene Prozesse
/// (stdout von `pipeline[i]` → stdin von `pipeline[i + 1]`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    /// Kurzname, z. B. `encode`, `mux`.
    pub label: String,
    pub pipeline: Vec<ProcessSpec>,
    pub progress: ProgressSource,
    /// Anteil am Gesamtfortschritt (relativ zu den anderen Schritten).
    pub weight: f64,
}

/// Was der Plan tut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanMode {
    Encode,
    Remux,
}

/// Benötigte Werkzeuge und FFmpeg-Encoder (Abgleich mit [`crate::capabilities`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Requirements {
    pub tools: BTreeSet<Tool>,
    pub ffmpeg_encoders: BTreeSet<String>,
}

impl Requirements {
    pub fn tool(mut self, tool: Tool) -> Self {
        self.tools.insert(tool);
        self
    }

    pub fn encoder(mut self, name: impl Into<String>) -> Self {
        self.tools.insert(Tool::Ffmpeg);
        self.ffmpeg_encoders.insert(name.into());
        self
    }

    pub fn merge(&mut self, other: Requirements) {
        self.tools.extend(other.tools);
        self.ffmpeg_encoders.extend(other.ffmpeg_encoders);
    }
}

/// Hinweis zur Ergebnisdatei, wird in der DB vermerkt (`videos.warnings`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlanWarning {
    /// Quelle ist bereits AV1/HEVC mit niedriger Bitrate → nur Remux.
    AlreadyEfficient {
        codec: String,
        bits_per_pixel: f64,
    },
    AudioTranscoded {
        index: u32,
        from: String,
        to: String,
    },
    ImageSubtitleDiscarded {
        index: u32,
        codec: String,
    },
    ImageSubtitleSidecar {
        index: u32,
        codec: String,
        path: PathBuf,
    },
    ContainerFallbackMkv {
        reasons: Vec<String>,
    },
    /// Coverbild der Quelle wird nicht in die MP4 übernommen.
    CoverArtDiscarded,
    /// Nur `0:V:0` wird gemappt, weitere Videostreams entfallen.
    ExtraVideoStreamsDiscarded {
        count: u64,
    },
    /// Anhänge (z. B. Schriften) passen nicht in MP4.
    AttachmentsDiscarded {
        count: u64,
    },
    /// HDR10-Quelle ohne vollständige Mastering-Display-/Content-Light-Daten.
    HdrMetadataIncomplete,
    /// Dynamische HDR-Metadaten (HDR10+, Dolby Vision) gehen verloren.
    HdrDynamicMetadataDropped {
        format: String,
    },
    /// Variable Bildrate wurde auf konstante Bildrate umgerechnet.
    VfrConvertedToCfr {
        fps: f64,
    },
}

impl fmt::Display for PlanWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyEfficient {
                codec,
                bits_per_pixel,
            } => write!(
                f,
                "Quelle ist bereits {codec} mit niedriger Bitrate ({bits_per_pixel:.3} bit/Pixel), nur umgepackt"
            ),
            Self::AudioTranscoded { index, from, to } => {
                write!(f, "Audiospur {index} von {from} nach {to} umgewandelt")
            }
            Self::ImageSubtitleDiscarded { index, codec } => {
                write!(f, "Bild-Untertitel {index} ({codec}) verworfen")
            }
            Self::ImageSubtitleSidecar { index, codec, path } => write!(
                f,
                "Bild-Untertitel {index} ({codec}) als Begleitdatei {} abgelegt",
                path.display()
            ),
            Self::ContainerFallbackMkv { reasons } => write!(
                f,
                "Auf MKV ausgewichen, da nicht verlustfrei in MP4: {}",
                reasons.join(", ")
            ),
            Self::CoverArtDiscarded => write!(f, "Coverbild verworfen"),
            Self::ExtraVideoStreamsDiscarded { count } => {
                write!(f, "Zusätzliche Videospur verworfen ({count})")
            }
            Self::AttachmentsDiscarded { count } => {
                write!(f, "Anhänge (z. B. Schriften) verworfen ({count})")
            }
            Self::HdrMetadataIncomplete => write!(
                f,
                "HDR10-Metadaten unvollständig (Mastering-Display oder Content-Light-Level fehlt)"
            ),
            Self::HdrDynamicMetadataDropped { format } => {
                write!(f, "Dynamische HDR-Metadaten ({format}) verworfen")
            }
            Self::VfrConvertedToCfr { fps } => {
                write!(
                    f,
                    "Variable Bildrate auf konstante {fps:.3} fps umgerechnet"
                )
            }
        }
    }
}

/// Fehler der Planung.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PlanError {
    #[error("Werkzeug `{0}` wird von diesem Encoder nicht unterstützt")]
    UnsupportedTool(&'static str),
    #[error("ungültiges Profil: {0}")]
    InvalidProfile(String),
}

impl From<BackendError> for PlanError {
    fn from(e: BackendError) -> Self {
        Self::InvalidProfile(e.to_string())
    }
}

/// Ein- und Ausgabeorte eines Jobs (lokale Pfade auf der Encoder-Maschine).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanIo {
    /// Original (z. B. `/data/work/<id>/original.mkv`).
    pub input: PathBuf,
    /// Lokales Arbeitsverzeichnis des Jobs.
    pub workdir: PathBuf,
}

/// Ergebnis von [`plan`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EncodePlan {
    /// Verwendetes Backend (`svtav1-essential`, `ffmpeg`, `remux`, `xav`).
    pub backend: &'static str,
    pub mode: PlanMode,
    pub container: Container,
    /// Codec des Ergebnisvideos.
    pub video_codec: String,
    /// Ergebnisdatei im Arbeitsverzeichnis.
    pub output: PathBuf,
    /// Begleitdateien (Bild-Untertitel).
    pub sidecars: Vec<PathBuf>,
    pub stream_map: StreamMap,
    pub steps: Vec<Step>,
    pub warnings: Vec<PlanWarning>,
    pub requirements: Requirements,
}

impl EncodePlan {
    /// Alle Kommandozeilen, eine Zeile je Schritt, Pipes mit ` | `.
    pub fn command_lines(&self) -> Vec<String> {
        self.steps
            .iter()
            .map(|s| {
                s.pipeline
                    .iter()
                    .map(ProcessSpec::command_line)
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .collect()
    }
}

/// Prüft `skip_if_already_efficient`: Codec aus `already_efficient.video_codecs`
/// mit niedriger Bitrate.
fn already_efficient(probe: &ProbeInfo, config: &EncoderConfig) -> Option<PlanWarning> {
    if !config.efficient_video_codecs().contains(&probe.video_codec) {
        return None;
    }
    let bpp = probe_ext::bits_per_pixel(probe)?;
    (bpp <= config.max_bits_per_pixel()).then(|| PlanWarning::AlreadyEfficient {
        codec: probe.video_codec.clone(),
        bits_per_pixel: bpp,
    })
}

/// Plant das Encoding von `io.input` mit `profile` (aus [`Backend::from_profile`]).
pub fn plan(
    profile: &Backend,
    probe: &ProbeInfo,
    config: &EncoderConfig,
    io: &PlanIo,
) -> Result<EncodePlan, PlanError> {
    let mut warnings = Vec::new();

    let mut profile = profile;
    let remux = Backend::Remux;
    if config.skip_if_already_efficient && *profile != Backend::Remux {
        if let Some(w) = already_efficient(probe, config) {
            warnings.push(w);
            profile = &remux;
        }
    }
    let backend = backend::backend_for(profile)?;

    let stem = io.workdir.join("out");
    let stream_map = mapping::build_stream_map(probe, config, &stem, &mut warnings);
    let output = stem.with_extension(stream_map.container.extension());

    let ctx = BackendContext {
        profile,
        probe,
        config,
        io,
        stream_map: &stream_map,
        output: &output,
    };
    let built = backend.build(&ctx)?;
    let mut steps = built.steps;
    warnings.extend(built.warnings);
    let mut requirements = backend.requirements(profile)?;

    for action in &stream_map.audio {
        if let mapping::AudioAction::Transcode { to, .. } = action {
            requirements.merge(Requirements::default().encoder(to.ffmpeg_encoder()));
        }
    }
    if stream_map
        .subtitles
        .iter()
        .any(|s| matches!(s, mapping::SubtitleAction::ToMovText { .. }))
    {
        requirements.merge(Requirements::default().encoder("mov_text"));
    }

    if !stream_map.sidecars.is_empty() {
        let mut args = backend::ffmpeg_prelude(None);
        args.extend(["-i".into(), io.input.to_string_lossy().into_owned()]);
        args.extend(mapping::sidecar_args(&stream_map.sidecars));
        steps.push(Step {
            label: "sidecar-subtitles".into(),
            pipeline: vec![ProcessSpec::new(Tool::Ffmpeg, args)],
            progress: ProgressSource::None,
            weight: 0.01,
        });
        requirements.tools.insert(Tool::Ffmpeg);
    }

    let mode = if matches!(profile, Backend::Remux) {
        PlanMode::Remux
    } else {
        PlanMode::Encode
    };

    Ok(EncodePlan {
        backend: backend.id(),
        mode,
        container: stream_map.container,
        video_codec: built.video_codec,
        output,
        sidecars: stream_map.sidecars.iter().map(|s| s.path.clone()).collect(),
        stream_map,
        steps,
        warnings,
        requirements,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FfmpegProfile, SvtAv1EssentialProfile};
    use crate::probe_ext::testing::{audio, probe, sub};
    use vp_common::probe::SubtitleKind;

    fn io() -> PlanIo {
        PlanIo {
            input: "/data/work/01J/original.mkv".into(),
            workdir: "/var/lib/vp/encoder/01J".into(),
        }
    }

    /// 1920×1080 bei 30 fps, `bit_rate` als Gesamtbitrate (kein Audio).
    fn probe_with(codec: &str, bit_rate: u64) -> ProbeInfo {
        ProbeInfo {
            video_codec: codec.into(),
            fps: Some(30.0),
            duration_s: 60.0,
            bitrate: Some(bit_rate),
            ..probe()
        }
    }

    fn essential() -> Backend {
        Backend::SvtAv1Essential(
            serde_json::from_value::<SvtAv1EssentialProfile>(
                serde_json::json!({"tool": "svtav1-essential"}),
            )
            .unwrap(),
        )
    }

    fn x265() -> Backend {
        Backend::Ffmpeg(
            serde_json::from_value::<FfmpegProfile>(
                serde_json::json!({"tool": "ffmpeg", "vcodec": "libx265", "crf": 24}),
            )
            .unwrap(),
        )
    }

    #[test]
    fn efficient_hevc_is_only_remuxed() {
        // 1920*1080*30 ≈ 62,2 Mpx/s; 3 Mbit/s ≈ 0,048 bit/Pixel
        let p = plan(
            &essential(),
            &probe_with("hevc", 3_000_000),
            &Default::default(),
            &io(),
        )
        .unwrap();
        assert_eq!(p.mode, PlanMode::Remux);
        assert_eq!(p.backend, "remux");
        assert!(matches!(
            p.warnings[0],
            PlanWarning::AlreadyEfficient { .. }
        ));
        assert!(p.command_lines()[0].contains("-tag:v hvc1"));
    }

    #[test]
    fn high_bitrate_hevc_or_h264_is_encoded() {
        let p = plan(
            &essential(),
            &probe_with("hevc", 20_000_000),
            &Default::default(),
            &io(),
        )
        .unwrap();
        assert_eq!(p.mode, PlanMode::Encode);
        let p = plan(
            &essential(),
            &probe_with("h264", 1_000_000),
            &Default::default(),
            &io(),
        )
        .unwrap();
        assert_eq!(p.mode, PlanMode::Encode);
    }

    #[test]
    fn skip_can_be_disabled() {
        let cfg = EncoderConfig {
            skip_if_already_efficient: false,
            ..Default::default()
        };
        let p = plan(&essential(), &probe_with("av1", 1_000_000), &cfg, &io()).unwrap();
        assert_eq!(p.mode, PlanMode::Encode);
    }

    #[test]
    fn xav_plan_requires_xav_and_ffmpeg() {
        let xav = Backend::Xav(serde_json::from_value(serde_json::json!({"tool": "xav"})).unwrap());
        let p = plan(
            &xav,
            &probe_with("h264", 5_000_000),
            &Default::default(),
            &io(),
        )
        .unwrap();
        assert_eq!(p.backend, "xav");
        let tools: Vec<_> = p.requirements.tools.iter().copied().collect();
        assert_eq!(tools, [Tool::Ffmpeg, Tool::Xav]);
    }

    #[test]
    fn requirements_include_audio_and_subtitle_encoders() {
        let mut probe = probe_with("h264", 5_000_000);
        probe.audio_streams = vec![audio("dts", 2)];
        probe.subtitle_streams = vec![sub("subrip", SubtitleKind::Text)];
        let p = plan(&x265(), &probe, &Default::default(), &io()).unwrap();
        let enc: Vec<_> = p.requirements.ffmpeg_encoders.iter().cloned().collect();
        assert_eq!(enc, ["aac", "libx265", "mov_text"]);
    }

    #[test]
    fn shell_quoting() {
        let spec = ProcessSpec::new(
            Tool::Ffmpeg,
            vec!["-i".into(), "/a b/it's.mkv".into(), "+faststart".into()],
        );
        assert_eq!(
            spec.command_line(),
            r"ffmpeg -i '/a b/it'\''s.mkv' +faststart"
        );
    }
}
