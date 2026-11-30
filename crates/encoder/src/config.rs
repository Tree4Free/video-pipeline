//! Konfiguration des Encoders (Design-Doc 6.4–6.6).
//!
//! Die Konfiguration ist `schemas/config/encoder.schema.json`; verwendet werden
//! die daraus generierten Typen aus `vp_common::generated`. Dieses Modul
//! ergänzt nur
//!
//! - Kurznamen für die generierten Typen,
//! - [`EncoderConfigExt`] mit Zugriffen, die `Option`-Abschnitte auf die
//!   Schema-Defaults abbilden,
//! - [`Backend`], die eindeutige Sicht auf ein Profil (siehe dort),
//! - [`ToolPaths`], die hostabhängigen Werkzeugpfade (nicht Teil der Konfiguration).

use std::path::PathBuf;

use serde_json::Value;
use vp_common::generated::{
    AlreadyEfficientConfig, AudioConfig, AudioConfigTranscodeCodec, EncoderConfigContainer,
    EncoderConfigFfmpegProfile, EncoderConfigProfile, EncoderConfigSvtAv1EssentialProfile,
    EncoderConfigXavProfile, SubtitleConfig, SubtitleConfigImageSubtitles, VerifyConfig,
};

pub use vp_common::generated::EncoderConfig;

/// Zielcontainer (`encoder.container`).
pub type Container = EncoderConfigContainer;
/// Zielformat für Audiospuren, die nicht kopiert werden (`encoder.audio.transcode_codec`).
pub type AudioCodec = AudioConfigTranscodeCodec;
/// Umgang mit Bild-Untertiteln in MP4 (`encoder.subtitles.image_subtitles`).
pub type ImageSubtitlePolicy = SubtitleConfigImageSubtitles;
/// `encoder.verify`.
pub type VerifySettings = VerifyConfig;
/// Ein Eintrag unter `encoder.profiles`.
pub type Profile = EncoderConfigProfile;
/// Profil `tool: svtav1-essential`.
pub type SvtAv1EssentialProfile = EncoderConfigSvtAv1EssentialProfile;
/// Profil `tool: xav`.
pub type XavProfile = EncoderConfigXavProfile;
/// Profil `tool: ffmpeg`.
pub type FfmpegProfile = EncoderConfigFfmpegProfile;

/// Dateiendung des Containers.
pub trait ContainerExt {
    fn extension(self) -> &'static str;
}

impl ContainerExt for Container {
    fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }
}

/// FFmpeg-Namen des Audio-Zielformats.
pub trait AudioCodecExt {
    /// FFmpeg-Encoder für dieses Zielformat.
    fn ffmpeg_encoder(self) -> &'static str;
    /// `codec_name` im Ergebnis.
    fn codec_name(self) -> &'static str;
}

impl AudioCodecExt for AudioCodec {
    fn ffmpeg_encoder(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Opus => "libopus",
        }
    }

    fn codec_name(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Opus => "opus",
        }
    }
}

/// Zugriffe auf [`EncoderConfig`], die fehlende Abschnitte (`Option`) durch die
/// Schema-Defaults ersetzen. Über `vp_common::config::effective_config` sind die
/// Abschnitte ohnehin gesetzt; so funktioniert auch `EncoderConfig::default()`.
pub trait EncoderConfigExt {
    /// Audio-Codecs, die unverändert kopiert werden (`audio.copy_codecs`).
    fn audio_copy_codecs(&self) -> Vec<String>;
    /// Zielformat umgewandelter Audiospuren (`audio.transcode_codec`).
    fn audio_transcode_codec(&self) -> AudioCodec;
    /// Bitrate je Kanal umgewandelter Audiospuren in kbit/s.
    fn audio_bitrate_per_channel_kbps(&self) -> u32;
    /// Umgang mit Bild-Untertiteln in MP4.
    fn image_subtitles(&self) -> ImageSubtitlePolicy;
    /// Codecs, die bei niedriger Bitrate nur umgepackt werden (`already_efficient.video_codecs`).
    fn efficient_video_codecs(&self) -> Vec<String>;
    /// Schwelle in Bit pro Pixel und Frame (`already_efficient.max_bits_per_pixel_frame`).
    fn max_bits_per_pixel(&self) -> f64;
    /// Einstellungen der Verifikation.
    fn verify_settings(&self) -> VerifySettings;
}

impl EncoderConfigExt for EncoderConfig {
    fn audio_copy_codecs(&self) -> Vec<String> {
        let audio = self.audio.clone().unwrap_or_default();
        audio.copy_codecs.iter().map(|c| c.to_string()).collect()
    }

    fn audio_transcode_codec(&self) -> AudioCodec {
        self.audio.clone().unwrap_or_default().transcode_codec
    }

    fn audio_bitrate_per_channel_kbps(&self) -> u32 {
        let audio: AudioConfig = self.audio.clone().unwrap_or_default();
        u32::try_from(audio.transcode_bitrate_kbps_per_channel)
            .unwrap_or(96)
            .max(1)
    }

    fn image_subtitles(&self) -> ImageSubtitlePolicy {
        let subtitles: SubtitleConfig = self.subtitles.clone().unwrap_or_default();
        subtitles.image_subtitles
    }

    fn efficient_video_codecs(&self) -> Vec<String> {
        let eff: AlreadyEfficientConfig = self.already_efficient.clone().unwrap_or_default();
        eff.video_codecs.iter().map(|c| c.to_string()).collect()
    }

    fn max_bits_per_pixel(&self) -> f64 {
        self.already_efficient
            .clone()
            .unwrap_or_default()
            .max_bits_per_pixel_frame
    }

    fn verify_settings(&self) -> VerifySettings {
        self.verify.clone().unwrap_or_default()
    }
}

/// Fehler beim Auflösen eines Profils.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BackendError {
    #[error("unbekanntes `tool` im Profil: {0}")]
    UnknownTool(String),
    #[error("ungültiges Profil für `{tool}`: {message}")]
    Invalid { tool: &'static str, message: String },
}

/// Die eindeutige Sicht auf ein Profil: welches Backend mit welchen Einstellungen.
///
/// Das Schema deklariert `tool` je Profil als einwertigen Enum; der generierte
/// `oneOf`-Typ [`Profile`] unterscheidet die Varianten daher am Wert von `tool`
/// (auch bei Profilen mit wenigen Feldern, z. B. `{"tool": "xav", "parallel_jobs": 1}`).
///
/// `Remux` ist kein Konfigurationsprofil, sondern eine interne Entscheidung der Planung.
#[derive(Debug, Clone, PartialEq)]
pub enum Backend {
    SvtAv1Essential(SvtAv1EssentialProfile),
    Xav(XavProfile),
    Ffmpeg(FfmpegProfile),
    Remux,
}

const SVT_KEYS: &[&str] = &[
    "tool",
    "parallel_jobs",
    "speed",
    "quality",
    "scd",
    "preset",
    "crf",
];
const XAV_KEYS: &[&str] = &["tool", "parallel_jobs", "workers", "target_quality"];
const FFMPEG_KEYS: &[&str] = &[
    "tool",
    "vcodec",
    "parallel_jobs",
    "crf",
    "preset",
    "pix_fmt",
    "quality",
    "global_quality",
    "tag",
];

impl Backend {
    /// Ordnet ein Profil aus `encoder.profiles` seinem Backend zu.
    pub fn from_profile(profile: &Profile) -> Result<Self, BackendError> {
        Ok(match profile {
            Profile::SvtAv1EssentialProfile(p) => Self::SvtAv1Essential(p.clone()),
            Profile::XavProfile(p) => Self::Xav(p.clone()),
            Profile::FfmpegProfile(p) => Self::Ffmpeg(p.clone()),
        })
    }

    /// Wie [`Backend::from_profile`], aber aus dem JSON-Objekt eines Profils
    /// (z. B. mit überschriebenen Feldern, siehe `bench`).
    pub fn from_json(value: Value) -> Result<Self, BackendError> {
        let tool = value
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let tool_name: &'static str = match tool.as_str() {
            "svtav1-essential" => "svtav1-essential",
            "xav" => "xav",
            "ffmpeg" => "ffmpeg",
            other => return Err(BackendError::UnknownTool(other.to_string())),
        };
        let profile: Profile =
            serde_json::from_value(value).map_err(|e| BackendError::Invalid {
                tool: tool_name,
                message: e.to_string(),
            })?;
        Self::from_profile(&profile)
    }

    /// Erlaubte Felder eines Profils für das Werkzeug `tool` (Wert des `tool`-Feldes).
    pub fn profile_keys(tool: &str) -> Option<&'static [&'static str]> {
        match tool {
            "svtav1-essential" => Some(SVT_KEYS),
            "xav" => Some(XAV_KEYS),
            "ffmpeg" => Some(FFMPEG_KEYS),
            _ => None,
        }
    }

    /// Wert des `tool`-Feldes (bzw. `remux`), z. B. für Fehlermeldungen.
    pub fn tool_name(&self) -> &'static str {
        match self {
            Self::SvtAv1Essential(_) => "svtav1-essential",
            Self::Xav(_) => "xav",
            Self::Ffmpeg(_) => "ffmpeg",
            Self::Remux => "remux",
        }
    }
}

/// Pfade der externen Werkzeuge. Hostabhängig und deshalb nicht Teil der
/// Konfiguration im Bucket, sondern Startparameter. Standard: Suche über `PATH`.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub struct ToolPaths {
    /// Pfad zu `ffmpeg`.
    #[arg(long = "ffmpeg", env = "VP_FFMPEG", default_value = "ffmpeg")]
    pub ffmpeg: PathBuf,
    /// Pfad zu `ffprobe`.
    #[arg(long = "ffprobe", env = "VP_FFPROBE", default_value = "ffprobe")]
    pub ffprobe: PathBuf,
    /// Pfad zu `SvtAv1EncApp`.
    #[arg(long = "svtav1", env = "VP_SVTAV1", default_value = "SvtAv1EncApp")]
    pub svtav1: PathBuf,
    /// Pfad zu `xav`.
    #[arg(long = "xav", env = "VP_XAV", default_value = "xav")]
    pub xav: PathBuf,
}

impl Default for ToolPaths {
    fn default() -> Self {
        Self {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            svtav1: "SvtAv1EncApp".into(),
            xav: "xav".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vp_common::config::effective_config;

    const PROFILES: &str = include_str!("../tests/fixtures/profiles.json");

    #[test]
    fn ext_returns_schema_defaults() {
        let cfg = EncoderConfig::default();
        assert_eq!(cfg.container, Container::Mp4);
        assert_eq!(cfg.audio_copy_codecs(), ["aac", "opus"]);
        assert_eq!(cfg.audio_transcode_codec(), AudioCodec::Aac);
        assert_eq!(cfg.audio_bitrate_per_channel_kbps(), 96);
        assert_eq!(cfg.image_subtitles(), ImageSubtitlePolicy::Sidecar);
        assert_eq!(cfg.efficient_video_codecs(), ["av1", "hevc"]);
        assert_eq!(cfg.max_bits_per_pixel(), 0.05);
        let verify = cfg.verify_settings();
        assert_eq!(verify.max_duration_diff_s, 1.0);
        assert!(!verify.sample_vmaf);
        assert!(cfg.keep_original_if_larger && !cfg.mkv_fallback);
    }

    #[test]
    fn effective_config_agrees_with_ext_defaults() {
        let cfg: EncoderConfig = effective_config(None).unwrap();
        assert_eq!(cfg.audio_copy_codecs(), ["aac", "opus"]);
        assert_eq!(cfg.audio_bitrate_per_channel_kbps(), 96);
        assert_eq!(cfg.image_subtitles(), ImageSubtitlePolicy::Sidecar);
    }

    #[test]
    fn profiles_fixture_matches_schema() {
        // `effective_config` validiert gegen encoder.schema.json.
        let cfg: EncoderConfig = effective_config(Some(PROFILES.as_bytes())).unwrap();
        assert_eq!(cfg.profiles.len(), 6);
        let bad = br#"{"profiles": {"x": {"tool": "handbrake"}}}"#;
        assert!(effective_config::<EncoderConfig>(Some(bad)).is_err());
        let typo = br#"{"profiles": {"x": {"tool": "ffmpeg", "vcodec": "libx265", "crff": 1}}}"#;
        assert!(effective_config::<EncoderConfig>(Some(typo)).is_err());
    }

    #[test]
    fn backend_from_generated_profiles() {
        let cfg: EncoderConfig = effective_config(Some(PROFILES.as_bytes())).unwrap();
        let by_name = |name: &str| {
            let (_, p) = cfg
                .profiles
                .iter()
                .find(|(k, _)| k.as_str() == name)
                .unwrap();
            Backend::from_profile(p).unwrap()
        };
        let Backend::SvtAv1Essential(svt) = by_name("av1-svt-essential") else {
            panic!("kein svtav1-essential");
        };
        assert!(svt.scd);
        // `{"tool": "xav", "parallel_jobs": 1}` würde der untagged-Typ als Svt-Profil lesen.
        let Backend::Xav(xav) = by_name("av1-xav") else {
            panic!("kein xav");
        };
        assert_eq!(xav.parallel_jobs.map(|j| j.0.get()), Some(1));
        let Backend::Ffmpeg(x265) = by_name("hevc-x265") else {
            panic!("kein ffmpeg");
        };
        assert_eq!(
            x265.preset.map(|p| p.to_string()).as_deref(),
            Some("medium")
        );
        assert_eq!(by_name("av1-svt-mainline").tool_name(), "ffmpeg");
        assert_eq!(Backend::Remux.tool_name(), "remux");
    }

    #[test]
    fn bare_xav_profile_is_not_taken_for_svt() {
        let cfg: EncoderConfig = effective_config(Some(
            br#"{"profiles": {"x": {"tool": "xav"}, "s": {"tool": "svtav1-essential"}}}"#,
        ))
        .unwrap();
        for (name, p) in &cfg.profiles {
            let b = Backend::from_profile(p).unwrap();
            match name.as_str() {
                "x" => assert!(matches!(b, Backend::Xav(_)), "{b:?}"),
                "s" => assert!(matches!(b, Backend::SvtAv1Essential(_)), "{b:?}"),
                _ => {} // Standardprofile aus den Schema-Defaults
            }
        }
    }

    #[test]
    fn minimal_profiles_deserialize_to_their_variant() {
        use vp_common::generated::EncoderConfigProfile as P;
        let xav: P = serde_json::from_str(r#"{"tool": "xav", "parallel_jobs": 1}"#).unwrap();
        assert!(matches!(xav, P::XavProfile(_)), "{xav:?}");
        let svt: P = serde_json::from_str(r#"{"tool": "svtav1-essential"}"#).unwrap();
        assert!(matches!(svt, P::SvtAv1EssentialProfile(_)), "{svt:?}");
        let ff: P = serde_json::from_str(r#"{"tool": "ffmpeg", "vcodec": "libx265"}"#).unwrap();
        assert!(matches!(ff, P::FfmpegProfile(_)), "{ff:?}");
        assert!(serde_json::from_str::<P>(r#"{"tool": "unbekannt"}"#).is_err());
        // A field of another tool is rejected instead of silently picking a variant.
        assert!(serde_json::from_str::<P>(r#"{"tool": "xav", "vcodec": "libx265"}"#).is_err());
    }

    #[test]
    fn default_profiles_map_to_the_tool_named_variant() {
        let cfg: EncoderConfig = effective_config(None).unwrap();
        assert!(!cfg.profiles.is_empty());
        for (name, p) in &cfg.profiles {
            let tool = serde_json::to_value(p).unwrap()["tool"]
                .as_str()
                .unwrap()
                .to_string();
            let b = Backend::from_profile(p).unwrap();
            assert_eq!(b.tool_name(), tool, "profile {name:?}");
        }
    }

    #[test]
    fn from_json_rejects_unknown_tool_and_foreign_fields() {
        let unknown = serde_json::json!({"tool": "handbrake"});
        assert!(matches!(
            Backend::from_json(unknown),
            Err(BackendError::UnknownTool(_))
        ));
        let foreign = serde_json::json!({"tool": "xav", "vcodec": "libx265"});
        assert!(matches!(
            Backend::from_json(foreign),
            Err(BackendError::Invalid { tool: "xav", .. })
        ));
        let ok = serde_json::json!({"tool": "xav", "parallel_jobs": 2});
        assert!(matches!(Backend::from_json(ok), Ok(Backend::Xav(_))));
    }

    #[test]
    fn tool_paths_default_to_path_lookup() {
        let t = ToolPaths::default();
        assert_eq!(t.ffmpeg, PathBuf::from("ffmpeg"));
        assert_eq!(t.svtav1, PathBuf::from("SvtAv1EncApp"));
        assert_eq!(t.xav, PathBuf::from("xav"));
    }
}
