//! Reine Planungsfunktion: aus Profil, Probe und Konfiguration wird ein
//! [`EncodePlan`] (Prozessliste, Stream-Mapping, Warnungen). Es wird nichts
//! ausgeführt – das übernimmt [`crate::runner`].

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use serde::Serialize;

use crate::backend::{self, BackendContext};
use crate::mapping::{self, StreamMap};
use crate::probe::ProbeInfo;
use crate::profile::{Container, EncoderConfig, EncoderProfile};

/// Externes Werkzeug. Der Pfad wird erst beim Ausführen über
/// [`crate::profile::ToolPaths`] aufgelöst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Ffmpeg,
    SvtAv1EncApp,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::SvtAv1EncApp => "SvtAv1EncApp",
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

/// Woher der Fortschritt eines Schritts gelesen wird.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProgressSource {
    /// Kein Fortschritt (nur Ende).
    None,
    /// `-progress pipe:1` auf stdout des Prozesses `process` (letzter der Pipe).
    FfmpegProgress {
        process: usize,
        duration_s: Option<f64>,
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
    UnknownSubtitleDiscarded {
        index: u32,
        codec: String,
    },
    VideoStreamDropped {
        index: u32,
        codec: String,
        attached_pic: bool,
    },
    AttachmentsDropped {
        count: usize,
    },
    ContainerFallbackMkv {
        reasons: Vec<String>,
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
            Self::UnknownSubtitleDiscarded { index, codec } => {
                write!(
                    f,
                    "Untertitel {index} mit unbekanntem Format {codec} verworfen"
                )
            }
            Self::VideoStreamDropped {
                index,
                codec,
                attached_pic,
            } => {
                let what = if *attached_pic {
                    "Coverbild"
                } else {
                    "Zusätzliche Videospur"
                };
                write!(f, "{what} {index} ({codec}) verworfen")
            }
            Self::AttachmentsDropped { count } => {
                write!(f, "{count} Anhang/Anhänge (z. B. Schriften) verworfen")
            }
            Self::ContainerFallbackMkv { reasons } => write!(
                f,
                "Auf MKV ausgewichen, da nicht verlustfrei in MP4: {}",
                reasons.join(", ")
            ),
        }
    }
}

/// Fehler der Planung.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PlanError {
    #[error("kein Videostream in der Quelle")]
    NoVideoStream,
    #[error("Werkzeug `{0}` wird von diesem Encoder nicht unterstützt")]
    UnsupportedTool(&'static str),
    #[error("ungültiges Profil: {0}")]
    InvalidProfile(String),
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
    /// Verwendetes Backend (`svtav1-essential`, `ffmpeg`, `remux`).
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

/// Bits pro Pixel und Frame des Haupt-Videostreams, falls berechenbar.
pub fn bits_per_pixel(probe: &ProbeInfo) -> Option<f64> {
    let v = probe.primary_video()?;
    let pixels = f64::from(v.width?) * f64::from(v.height?) * v.fps?;
    let br = probe.video_bit_rate()? as f64;
    (pixels > 0.0).then(|| br / pixels)
}

/// Prüft `skip_if_already_efficient`: AV1/HEVC mit niedriger Bitrate.
fn already_efficient(probe: &ProbeInfo, config: &EncoderConfig) -> Option<PlanWarning> {
    let v = probe.primary_video()?;
    if !matches!(v.codec_name.as_str(), "av1" | "hevc") {
        return None;
    }
    let bpp = bits_per_pixel(probe)?;
    (bpp <= config.efficient_max_bits_per_pixel).then(|| PlanWarning::AlreadyEfficient {
        codec: v.codec_name.clone(),
        bits_per_pixel: bpp,
    })
}

/// Plant das Encoding von `io.input` nach `profile`.
pub fn plan(
    profile: &EncoderProfile,
    probe: &ProbeInfo,
    config: &EncoderConfig,
    io: &PlanIo,
) -> Result<EncodePlan, PlanError> {
    let mut warnings = Vec::new();

    let mut profile = profile;
    let remux = EncoderProfile::Remux;
    if config.skip_if_already_efficient && *profile != EncoderProfile::Remux {
        if let Some(w) = already_efficient(probe, config) {
            warnings.push(w);
            profile = &remux;
        }
    }
    let backend = backend::backend_for(profile)?;

    let stem = io.workdir.join("out");
    let stream_map = mapping::build_stream_map(probe, config, &stem, &mut warnings)
        .ok_or(PlanError::NoVideoStream)?;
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
        let mut args = backend::ffmpeg_prelude(false);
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

    let mode = if matches!(profile, EncoderProfile::Remux) {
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
    use crate::probe::{ProbeStream, StreamKind};
    use crate::profile::{FfmpegSettings, SvtAv1EssentialSettings};

    fn io() -> PlanIo {
        PlanIo {
            input: "/data/work/01J/original.mkv".into(),
            workdir: "/var/lib/vp/encoder/01J".into(),
        }
    }

    fn probe_with(codec: &str, bit_rate: u64) -> ProbeInfo {
        ProbeInfo {
            format_name: "matroska,webm".into(),
            duration_s: Some(60.0),
            bit_rate: None,
            streams: vec![ProbeStream {
                width: Some(1920),
                height: Some(1080),
                fps: Some(30.0),
                bit_rate: Some(bit_rate),
                ..ProbeStream::new(0, StreamKind::Video, codec)
            }],
        }
    }

    fn essential() -> EncoderProfile {
        EncoderProfile::SvtAv1Essential(SvtAv1EssentialSettings {
            speed: Some("slow".into()),
            quality: Some("medium".into()),
            scd: Some(true),
            ..Default::default()
        })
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
    fn no_video_is_an_error() {
        let probe = ProbeInfo {
            streams: vec![ProbeStream::new(0, StreamKind::Audio, "aac")],
            ..Default::default()
        };
        assert_eq!(
            plan(&essential(), &probe, &Default::default(), &io()),
            Err(PlanError::NoVideoStream)
        );
    }

    #[test]
    fn xav_is_not_supported_here() {
        let err = plan(
            &EncoderProfile::Xav {},
            &probe_with("h264", 1),
            &Default::default(),
            &io(),
        )
        .unwrap_err();
        assert_eq!(err, PlanError::UnsupportedTool("xav"));
    }

    #[test]
    fn requirements_include_audio_and_subtitle_encoders() {
        let mut probe = probe_with("h264", 5_000_000);
        probe
            .streams
            .push(ProbeStream::new(1, StreamKind::Audio, "dts"));
        probe
            .streams
            .push(ProbeStream::new(2, StreamKind::Subtitle, "subrip"));
        let profile = EncoderProfile::Ffmpeg(FfmpegSettings {
            vcodec: "libx265".into(),
            crf: Some(24),
            preset: None,
            pix_fmt: None,
            quality: None,
            global_quality: None,
            tag: None,
            extra_args: vec![],
        });
        let p = plan(&profile, &probe, &Default::default(), &io()).unwrap();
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
