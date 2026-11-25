//! Encoder-Profile und die für die Planung relevanten Encoder-Einstellungen
//! (Design-Doc 6.4, 6.5).
//!
//! Vorläufige, encoder-eigene Typen: Sobald die Konfigurationsschemas aus
//! Issue #2 gemergt sind, werden diese Strukturen durch die generierten Typen
//! aus `schemas/config/encoder.schema.json` ersetzt. Feldnamen folgen deshalb
//! bewusst dem YAML-Beispiel aus 6.4.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Ein Eintrag unter `profiles:` (6.4). Der Diskriminator ist `tool`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "kebab-case")]
pub enum EncoderProfile {
    /// `ffmpeg | SvtAv1EncApp → IVF → Remux` (Standardprofil `av1-svt-essential`).
    #[serde(rename = "svtav1-essential")]
    SvtAv1Essential(SvtAv1EssentialSettings),
    /// Ein Encoder direkt in FFmpeg (`libsvtav1`, `libx265`, `hevc_videotoolbox`, `hevc_qsv`).
    Ffmpeg(FfmpegSettings),
    /// Kein Encoding, nur Umpacken in den Zielcontainer nach den Regeln aus 6.5.
    Remux,
    /// xav-Backend – eigenes Issue (#33). Wird hier nur erkannt, damit eine
    /// Konfiguration mit `av1-xav` gelesen werden kann.
    Xav {},
}

impl EncoderProfile {
    /// Wert des `tool`-Feldes, z. B. für Fehlermeldungen.
    pub fn tool_name(&self) -> &'static str {
        match self {
            Self::SvtAv1Essential(_) => "svtav1-essential",
            Self::Ffmpeg(_) => "ffmpeg",
            Self::Remux => "remux",
            Self::Xav {} => "xav",
        }
    }
}

/// Einstellungen für `SvtAv1EncApp` aus SVT-AV1-Essential (6.3).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SvtAv1EssentialSettings {
    /// `--speed` (slower … faster).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<String>,
    /// `--quality` (higher … lower).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    /// `--scd 1` (Szenenwechsel-Erkennung).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scd: Option<bool>,
    /// Direktes `--preset`, falls gesetzt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<i32>,
    /// Direktes `--crf`, falls gesetzt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crf: Option<u32>,
    /// Pixelformat der y4m-Pipe; Standard `yuv420p10le` (Essential erzwingt 10 Bit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pix_fmt: Option<String>,
    /// Zusätzliche Argumente für `SvtAv1EncApp`, unverändert angehängt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

/// Einstellungen für ein FFmpeg-Profil (6.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FfmpegSettings {
    /// FFmpeg-Encodername, z. B. `libx265`.
    pub vcodec: String,
    /// `-crf`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crf: Option<u32>,
    /// `-preset` – Zahl (`libsvtav1`) oder Name (`libx265`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<Scalar>,
    /// `-pix_fmt`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pix_fmt: Option<String>,
    /// `-q:v` (z. B. `hevc_videotoolbox`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<Scalar>,
    /// `-global_quality` (z. B. `hevc_qsv`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_quality: Option<u32>,
    /// `-tag:v` (z. B. `hvc1`). Für H.265 in MP4 wird `hvc1` auch ohne Angabe gesetzt (6.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Zusätzliche Ausgabeoptionen für den Videostream, unverändert vor der Ausgabedatei.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

/// Zahl oder Zeichenkette, wie sie im YAML vorkommen kann (`preset: 6` / `preset: medium`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    Int(i64),
    Float(f64),
    Str(String),
}

impl fmt::Display for Scalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(v) => write!(f, "{v}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::Str(v) => f.write_str(v),
        }
    }
}

/// Zielcontainer (`encoder.container`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    #[default]
    Mp4,
    Mkv,
}

impl Container {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }
}

/// Zielformat für Audiospuren, die nicht in MP4 kopiert werden (6.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioCodec {
    #[default]
    Aac,
    Opus,
}

impl AudioCodec {
    /// FFmpeg-Encoder für dieses Zielformat.
    pub fn ffmpeg_encoder(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Opus => "libopus",
        }
    }

    pub fn codec_name(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Opus => "opus",
        }
    }
}

/// Umgang mit Bild-Untertiteln (PGS, VobSub) in MP4 (6.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSubtitlePolicy {
    /// Verwerfen und Warnung vermerken.
    #[default]
    Discard,
    /// Als Begleitdatei (`.mks`) ablegen und Warnung vermerken.
    Sidecar,
}

/// Pfade der externen Werkzeuge. Standard: Suche über `PATH`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolPaths {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub svtav1: PathBuf,
}

impl Default for ToolPaths {
    fn default() -> Self {
        Self {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            svtav1: "SvtAv1EncApp".into(),
        }
    }
}

/// Teil von `encoder:` (6.4/6.5), den die Planung braucht.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EncoderConfig {
    /// Zielcontainer, Standard MP4.
    pub container: Container,
    /// AV1/HEVC mit niedriger Bitrate → nur Remux.
    pub skip_if_already_efficient: bool,
    /// Schwelle für „niedrige Bitrate“ in Bit pro Pixel und Frame
    /// (Videobitrate / (Breite × Höhe × fps)). Startwert, per Benchmark (M4) festlegen.
    pub efficient_max_bits_per_pixel: f64,
    /// Zielformat für Audiospuren, die nicht kopiert werden können.
    pub audio_fallback_codec: AudioCodec,
    /// Bitrate je Kanal für umgewandelte Audiospuren (kbit/s).
    pub audio_bitrate_per_channel_kbps: u32,
    /// Umgang mit Bild-Untertiteln in MP4.
    pub image_subtitles: ImageSubtitlePolicy,
    /// Automatisch auf MKV ausweichen, wenn MP4 nicht verlustfrei möglich ist (Standard: aus).
    pub mkv_fallback: bool,
    /// Ist das Ergebnis größer als das Original, stattdessen das Original umpacken (6.6).
    pub keep_original_if_larger: bool,
    /// Einstellungen der Verifikation nach dem Encoding (6.6).
    pub verify: VerifySettings,
    /// Pfade der externen Werkzeuge.
    pub tools: ToolPaths,
}

/// `encoder.verify` (6.6). Namen und Standardwerte wie in `encoder.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VerifySettings {
    /// Erlaubte Abweichung der Dauer zwischen Quelle und Ergebnis in Sekunden.
    pub max_duration_diff_s: f64,
    /// Optionale VMAF-Stichprobe (rein informativ).
    pub sample_vmaf: bool,
}

impl Default for VerifySettings {
    fn default() -> Self {
        Self {
            max_duration_diff_s: 1.0,
            sample_vmaf: false,
        }
    }
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            container: Container::Mp4,
            skip_if_already_efficient: true,
            efficient_max_bits_per_pixel: 0.08,
            audio_fallback_codec: AudioCodec::Aac,
            audio_bitrate_per_channel_kbps: 80,
            image_subtitles: ImageSubtitlePolicy::Discard,
            mkv_fallback: false,
            keep_original_if_larger: true,
            verify: VerifySettings::default(),
            tools: ToolPaths::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_design_doc_profiles() {
        let json = r#"{
            "av1-svt-essential": {"tool": "svtav1-essential", "speed": "slow", "quality": "medium", "scd": true},
            "av1-xav": {"tool": "xav", "parallel_jobs": 1, "workers": "auto", "target_quality": null},
            "av1-svt-mainline": {"tool": "ffmpeg", "vcodec": "libsvtav1", "crf": 32, "preset": 6, "pix_fmt": "yuv420p10le"},
            "hevc-x265": {"tool": "ffmpeg", "vcodec": "libx265", "crf": 24, "preset": "medium", "tag": "hvc1"},
            "hevc-videotoolbox": {"tool": "ffmpeg", "vcodec": "hevc_videotoolbox", "quality": 60, "tag": "hvc1"},
            "hevc-qsv": {"tool": "ffmpeg", "vcodec": "hevc_qsv", "global_quality": 24, "tag": "hvc1"},
            "remux": {"tool": "remux"}
        }"#;
        let profiles: std::collections::BTreeMap<String, EncoderProfile> =
            serde_json::from_str(json).unwrap();
        assert_eq!(profiles.len(), 7);
        assert_eq!(profiles["av1-xav"], EncoderProfile::Xav {});
        let EncoderProfile::Ffmpeg(x265) = &profiles["hevc-x265"] else {
            panic!("hevc-x265 ist kein ffmpeg-Profil");
        };
        assert_eq!(x265.preset, Some(Scalar::Str("medium".into())));
    }

    #[test]
    fn rejects_unknown_tool_and_fields() {
        assert!(serde_json::from_str::<EncoderProfile>(r#"{"tool": "handbrake"}"#).is_err());
        assert!(
            serde_json::from_str::<EncoderProfile>(
                r#"{"tool": "ffmpeg", "vcodec": "libx265", "crff": 1}"#
            )
            .is_err()
        );
    }

    #[test]
    fn config_defaults_follow_design_doc() {
        let cfg: EncoderConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.container, Container::Mp4);
        assert!(cfg.skip_if_already_efficient);
        assert!(!cfg.mkv_fallback);
        assert_eq!(cfg.image_subtitles, ImageSubtitlePolicy::Discard);
        assert!(cfg.keep_original_if_larger);
        assert_eq!(cfg.verify, VerifySettings::default());
        assert_eq!(cfg.verify.max_duration_diff_s, 1.0);
        assert!(!cfg.verify.sample_vmaf);
    }

    #[test]
    fn verify_fields_parse_from_example_config() {
        let example: serde_json::Value = serde_json::from_str(include_str!(
            "../../../schemas/examples/config/encoder.json"
        ))
        .unwrap();
        let subset = serde_json::json!({
            "keep_original_if_larger": example["keep_original_if_larger"],
            "verify": example["verify"],
        });
        let cfg: EncoderConfig = serde_json::from_value(subset).unwrap();
        assert!(cfg.keep_original_if_larger);
        assert_eq!(cfg.verify.max_duration_diff_s, 1.0);
        assert!(serde_json::from_str::<EncoderConfig>(r#"{"verify": {"typo": 1}}"#).is_err());
    }
}
