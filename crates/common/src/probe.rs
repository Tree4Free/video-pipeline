//! `ffprobe`-Wrapper und Metadatenmodell (Design-Doc 5.2, 6.1, 6.6, 8.2).
//!
//! `ffprobe` wird als externer Prozess aufgerufen
//! (`ffprobe -v error -print_format json -show_format -show_streams <datei>`).
//! Der Aufruf steckt hinter [`ProbeRunner`], damit Tests ohne `ffprobe` laufen;
//! das Parsing ([`parse_probe_output`]) ist eine reine Funktion.
//!
//! [`ProbeInfo`] serialisiert genau nach `schemas/defs/probe-info.schema.json`
//! (geprüft per Test gegen das Schema).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Fehler beim Ermitteln der Metadaten einer Datei.
///
/// Zuordnung zu den Reject-Codes (Design-Doc 5.2): [`ProbeError::NoVideoStream`]
/// → `NO_VIDEO_STREAM`, alle anderen → `PROBE_FAILED`.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// `ffprobe` konnte nicht gestartet werden (nicht installiert, keine Rechte …).
    #[error("failed to start {binary}: {source}")]
    Spawn {
        binary: String,
        #[source]
        source: std::io::Error,
    },
    /// `ffprobe` hat nicht innerhalb der Zeitgrenze geantwortet.
    #[error("ffprobe timed out after {0:?}")]
    Timeout(Duration),
    /// `ffprobe` ist mit einem Fehler beendet worden (z. B. defekte Datei).
    #[error("ffprobe failed (exit code {exit_code:?}): {stderr}")]
    ProcessFailed {
        exit_code: Option<i32>,
        stderr: String,
    },
    /// Die Ausgabe war kein JSON im erwarteten Format.
    #[error("ffprobe returned invalid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    /// Die Datei enthält keinen Videostream (Cover-Bilder zählen nicht).
    #[error("no video stream found")]
    NoVideoStream,
    /// Ein im Schema verpflichtendes Feld fehlt in der ffprobe-Ausgabe oder ist
    /// ungültig (z. B. Breite 0, keine Dauer).
    #[error("ffprobe output lacks required field `{0}`")]
    MissingField(&'static str),
}

/// Unverarbeitete Ausgabe eines `ffprobe`-Laufs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProbeOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Führt `ffprobe` für eine Datei aus. In Tests durch eine Attrappe ersetzbar.
pub trait ProbeRunner: Send + Sync {
    fn run(&self, path: &Path) -> impl Future<Output = Result<RawProbeOutput, ProbeError>> + Send;
}

/// Echter Aufruf von `ffprobe` als Kindprozess.
#[derive(Debug, Clone)]
pub struct FfprobeRunner {
    binary: PathBuf,
    timeout: Option<Duration>,
}

impl Default for FfprobeRunner {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("ffprobe"),
            timeout: Some(Duration::from_secs(60)),
        }
    }
}

impl FfprobeRunner {
    /// `ffprobe` aus dem `PATH`, Zeitgrenze 60 s.
    pub fn new() -> Self {
        Self::default()
    }

    /// Anderes `ffprobe`-Binary verwenden.
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    /// Zeitgrenze setzen (`None` = keine).
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }
}

impl ProbeRunner for FfprobeRunner {
    async fn run(&self, path: &Path) -> Result<RawProbeOutput, ProbeError> {
        let child = tokio::process::Command::new(&self.binary)
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| ProbeError::Spawn {
                binary: self.binary.display().to_string(),
                source,
            })?;

        let wait = child.wait_with_output();
        let output = match self.timeout {
            Some(limit) => tokio::time::timeout(limit, wait)
                .await
                .map_err(|_| ProbeError::Timeout(limit))?,
            None => wait.await,
        }
        .map_err(|source| ProbeError::Spawn {
            binary: self.binary.display().to_string(),
            source,
        })?;

        Ok(RawProbeOutput {
            success: output.status.success(),
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}
/// Ermittelt [`ProbeInfo`] für Dateien über einen [`ProbeRunner`].
#[derive(Debug, Clone, Default)]
pub struct Prober<R = FfprobeRunner> {
    runner: R,
}

impl<R: ProbeRunner> Prober<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }

    /// Prüft eine Datei. `path` ist ein echter Dateisystempfad (nicht logisch).
    pub async fn probe(&self, path: &Path) -> Result<ProbeInfo, ProbeError> {
        let raw = self.runner.run(path).await?;
        tracing::debug!(
            path = %path.display(),
            exit_code = raw.exit_code,
            stderr = %raw.stderr,
            "ffprobe finished"
        );
        parse_probe_output(&raw)
    }
}

/// Wertet die Ausgabe eines `ffprobe`-Laufs aus.
pub fn parse_probe_output(raw: &RawProbeOutput) -> Result<ProbeInfo, ProbeError> {
    if !raw.success {
        return Err(ProbeError::ProcessFailed {
            exit_code: raw.exit_code,
            stderr: raw.stderr.clone(),
        });
    }
    parse_probe_json(&raw.stdout)
}

/// Wertet das JSON von `ffprobe -print_format json -show_format -show_streams` aus.
pub fn parse_probe_json(json: &[u8]) -> Result<ProbeInfo, ProbeError> {
    let raw: ffprobe_json::Output = serde_json::from_slice(json)?;
    ProbeInfo::from_ffprobe(raw)
}

/// HDR-Verfahren eines Videostreams (`schemas/defs/probe-info`, Feld `hdr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrFormat {
    /// Kein HDR.
    Sdr,
    /// PQ (SMPTE ST 2084) mit statischen Metadaten.
    Hdr10,
    /// PQ mit dynamischen Metadaten nach SMPTE ST 2094-40.
    #[serde(rename = "hdr10plus")]
    Hdr10Plus,
    /// Hybrid Log-Gamma (ARIB STD-B67).
    Hlg,
    /// Dolby Vision (Konfigurationsdatensatz vorhanden).
    DolbyVision,
}

/// Art einer Untertitelspur: Text lässt sich nach `mov_text` (MP4) wandeln, Bild nicht.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleKind {
    Text,
    Image,
}

/// Audiospur (`schemas/defs/audio-stream`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioStream {
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    /// Bit/s, sofern bekannt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u64>,
    /// Hz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Sprach-Tag; `und` wird weggelassen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Untertitelspur (`schemas/defs/subtitle-stream`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleStream {
    pub codec: String,
    pub kind: SubtitleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Technische Metadaten einer Videodatei (`schemas/defs/probe-info`).
///
/// Entspricht den `src_*`- bzw. Ergebnis-Spalten in `videos` (Design-Doc 8.2);
/// `src_audio_codecs` = [`ProbeInfo::audio_codecs`]. Gewertet wird der erste
/// Videostream, der kein Cover-Bild ist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeInfo {
    /// Roher ffprobe-`format_name`, z. B. `matroska,webm`.
    pub container: String,
    pub video_codec: String,
    pub width: u32,
    pub height: u32,
    /// Bildrate (`avg_frame_rate`, ersatzweise `r_frame_rate`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Bit je Farbkomponente, aus `pix_fmt` abgeleitet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    pub hdr: HdrFormat,
    pub duration_s: f64,
    pub size_bytes: u64,
    /// Gesamtbitrate in Bit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u64>,
    pub audio_streams: Vec<AudioStream>,
    pub subtitle_streams: Vec<SubtitleStream>,
    /// Mindestens ein Videostream ist ein Coverbild. `None` = unbekannt (ältere Events).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<bool>,
    /// Videostreams ohne Cover neben dem Hauptvideo. `None` = unbekannt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_video_streams: Option<u64>,
    /// Anhang-Streams (z. B. Schriften). `None` = unbekannt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_count: Option<u64>,
    /// Farbraum, Transfer, Matrix und Range des Hauptvideos. `None` = unbekannt/keine Angaben.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<ColorInfo>,
    /// Mastering-Display-Metadaten. `None` = nicht vorhanden oder unvollständig.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mastering_display: Option<MasteringDisplay>,
    /// Content-Light-Level. `None` = nicht vorhanden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_light: Option<ContentLight>,
    /// `r_frame_rate` und `avg_frame_rate` weichen um mehr als 1 % ab (Heuristik).
    /// `None` = unbekannt (ältere Events oder eine Rate fehlt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vfr: Option<bool>,
}

/// Farbangaben des Hauptvideos (`probe-info.color`), ffprobe-Namen; `unknown` entfällt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColorInfo {
    /// `color_primaries`, z. B. `bt2020`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primaries: Option<String>,
    /// `color_transfer`, z. B. `smpte2084`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<String>,
    /// `color_space`, z. B. `bt2020nc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix: Option<String>,
    /// `color_range`, `tv` oder `pc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
}

/// Mastering-Display-Metadaten (SMPTE ST 2086, `probe-info.mastering_display`).
///
/// Chromatizitäten als CIE-1931-xy (0–1), Leuchtdichte in cd/m².
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MasteringDisplay {
    pub red_x: f64,
    pub red_y: f64,
    pub green_x: f64,
    pub green_y: f64,
    pub blue_x: f64,
    pub blue_y: f64,
    pub white_x: f64,
    pub white_y: f64,
    pub min_luminance: f64,
    pub max_luminance: f64,
}

/// Content-Light-Level (CTA-861.3, `probe-info.content_light`), cd/m².
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentLight {
    pub max_cll: u32,
    pub max_fall: u32,
}

impl ProbeInfo {
    /// Best audio stream: most channels, then highest bitrate (unknown counts as 0).
    ///
    /// On a tie the last stream wins (`Iterator::max_by_key` semantics). Shared by the
    /// quality comparison (analyzer) and the `src_audio_*` projection (catalog).
    pub fn best_audio_stream(&self) -> Option<&AudioStream> {
        self.audio_streams
            .iter()
            .max_by_key(|a| (a.channels.unwrap_or(0), a.bitrate.unwrap_or(0)))
    }

    /// Bit rate of the main video in bit/s: total bit rate minus the known audio bit
    /// rates. `None` if the total is missing or nothing is left.
    pub fn video_bit_rate(&self) -> Option<u64> {
        let total = self.bitrate?;
        let audio: u64 = self.audio_streams.iter().filter_map(|a| a.bitrate).sum();
        total.checked_sub(audio).filter(|b| *b > 0)
    }

    /// Bits per pixel and frame of the main video: [`Self::video_bit_rate`] divided by
    /// `width × height × fps`. `None` if the bit rate or frame rate is unknown or the
    /// frame has no pixels.
    pub fn bits_per_pixel(&self) -> Option<f64> {
        let pixels = f64::from(self.width) * f64::from(self.height) * self.fps?;
        let bit_rate = self.video_bit_rate()? as f64;
        (pixels > 0.0).then(|| bit_rate / pixels)
    }

    /// Codecs aller Audiospuren in Dateireihenfolge (`src_audio_codecs`).
    pub fn audio_codecs(&self) -> Vec<&str> {
        self.audio_streams
            .iter()
            .map(|a| a.codec.as_str())
            .collect()
    }

    fn from_ffprobe(raw: ffprobe_json::Output) -> Result<Self, ProbeError> {
        let format = raw.format;
        let video = raw
            .streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video") && !s.disposition.is_cover())
            .ok_or(ProbeError::NoVideoStream)?;

        let audio_streams = raw
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("audio"))
            .map(|s| AudioStream {
                codec: s.codec(),
                channels: s.channels.filter(|&c| c > 0),
                bitrate: parse_u64(s.bit_rate.as_deref()),
                sample_rate: parse_u64(s.sample_rate.as_deref())
                    .and_then(|r| u32::try_from(r).ok())
                    .filter(|&r| r > 0),
                language: s.language(),
            })
            .collect();

        let subtitle_streams = raw
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("subtitle"))
            .map(|s| {
                let codec = s.codec();
                SubtitleStream {
                    kind: subtitle_kind(&codec),
                    codec,
                    language: s.language(),
                }
            })
            .collect();

        let cover_art = raw
            .streams
            .iter()
            .any(|s| s.codec_type.as_deref() == Some("video") && s.disposition.is_cover());
        let video_count = raw
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("video") && !s.disposition.is_cover())
            .count();
        let attachment_count = raw
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("attachment"))
            .count();

        let fps = parse_rate(video.avg_frame_rate.as_deref())
            .or_else(|| parse_rate(video.r_frame_rate.as_deref()));
        let vfr = match (
            parse_rate(video.r_frame_rate.as_deref()),
            parse_rate(video.avg_frame_rate.as_deref()),
        ) {
            (Some(r), Some(a)) => Some((r - a).abs() / r.max(a) > 0.01),
            _ => None,
        };
        let bit_depth = video
            .pix_fmt
            .as_deref()
            .and_then(bit_depth_from_pix_fmt)
            .or_else(|| {
                parse_u64(video.bits_per_raw_sample.as_deref()).and_then(|b| u8::try_from(b).ok())
            })
            .filter(|b| (1..=16).contains(b));
        let duration_s = parse_f64(format.duration.as_deref())
            .or_else(|| parse_f64(video.duration.as_deref()))
            .or_else(|| video.tags.get("DURATION").and_then(|d| parse_timestamp(d)))
            .ok_or(ProbeError::MissingField("duration_s"))?;

        Ok(Self {
            container: non_empty(format.format_name)
                .ok_or(ProbeError::MissingField("container"))?,
            video_codec: video.codec(),
            width: video
                .width
                .filter(|&w| w > 0)
                .ok_or(ProbeError::MissingField("width"))?,
            height: video
                .height
                .filter(|&h| h > 0)
                .ok_or(ProbeError::MissingField("height"))?,
            fps,
            bit_depth,
            hdr: detect_hdr(video),
            duration_s,
            size_bytes: parse_u64(format.size.as_deref())
                .ok_or(ProbeError::MissingField("size_bytes"))?,
            bitrate: parse_u64(format.bit_rate.as_deref()),
            audio_streams,
            subtitle_streams,
            cover_art: Some(cover_art),
            extra_video_streams: Some(video_count.saturating_sub(1) as u64),
            attachment_count: Some(attachment_count as u64),
            color: color_info(video),
            mastering_display: mastering_display(video),
            content_light: content_light(video),
            vfr,
        })
    }
}

/// ffprobe-Farbname; leer und `unknown` entfallen.
fn color_name(value: &Option<String>) -> Option<String> {
    let v = value.as_deref()?.trim();
    (!v.is_empty() && !v.eq_ignore_ascii_case("unknown")).then(|| v.to_owned())
}

fn color_info(video: &ffprobe_json::Stream) -> Option<ColorInfo> {
    let info = ColorInfo {
        primaries: color_name(&video.color_primaries),
        transfer: color_name(&video.color_transfer),
        matrix: color_name(&video.color_space),
        range: color_name(&video.color_range),
    };
    (info != ColorInfo::default()).then_some(info)
}

const MASTERING_DISPLAY: &str = "Mastering display metadata";
const CONTENT_LIGHT: &str = "Content light level metadata";

fn side_data<'a>(
    video: &'a ffprobe_json::Stream,
    kind: &str,
) -> Option<&'a ffprobe_json::SideData> {
    video
        .side_data_list
        .iter()
        .find(|s| s.side_data_type.as_deref() == Some(kind))
}

/// All ten values must be present and inside the schema ranges, otherwise `None`.
fn mastering_display(video: &ffprobe_json::Stream) -> Option<MasteringDisplay> {
    let sd = side_data(video, MASTERING_DISPLAY)?;
    let chroma = |v: &Option<ffprobe_json::Number>| {
        parse_fraction(v.as_ref()?).filter(|x| (0.0..=1.0).contains(x))
    };
    let luminance = |v: &Option<ffprobe_json::Number>| parse_fraction(v.as_ref()?);
    let parsed = (|| {
        Some(MasteringDisplay {
            red_x: chroma(&sd.red_x)?,
            red_y: chroma(&sd.red_y)?,
            green_x: chroma(&sd.green_x)?,
            green_y: chroma(&sd.green_y)?,
            blue_x: chroma(&sd.blue_x)?,
            blue_y: chroma(&sd.blue_y)?,
            white_x: chroma(&sd.white_point_x)?,
            white_y: chroma(&sd.white_point_y)?,
            min_luminance: luminance(&sd.min_luminance)?,
            max_luminance: luminance(&sd.max_luminance)?,
        })
    })();
    if parsed.is_none() {
        tracing::debug!("incomplete or invalid mastering display metadata ignored");
    }
    parsed
}

fn content_light(video: &ffprobe_json::Stream) -> Option<ContentLight> {
    let sd = side_data(video, CONTENT_LIGHT)?;
    let level = |v: &Option<ffprobe_json::Number>| {
        let v = parse_fraction(v.as_ref()?)?;
        (v.fract() == 0.0 && v <= f64::from(u32::MAX)).then_some(v as u32)
    };
    Some(ContentLight {
        max_cll: level(&sd.max_content)?,
        max_fall: level(&sd.max_average)?,
    })
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// Rohstruktur der ffprobe-JSON-Ausgabe (nur benötigte Felder).
mod ffprobe_json {
    use std::collections::HashMap;

    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    pub struct Output {
        #[serde(default)]
        pub streams: Vec<Stream>,
        pub format: Format,
    }

    #[derive(Debug, Deserialize)]
    pub struct Format {
        pub format_name: Option<String>,
        pub duration: Option<String>,
        pub size: Option<String>,
        pub bit_rate: Option<String>,
    }

    #[derive(Debug, Deserialize)]
    pub struct Stream {
        pub codec_name: Option<String>,
        pub codec_type: Option<String>,
        pub width: Option<u32>,
        pub height: Option<u32>,
        pub pix_fmt: Option<String>,
        pub bits_per_raw_sample: Option<String>,
        pub color_transfer: Option<String>,
        pub color_primaries: Option<String>,
        pub color_space: Option<String>,
        pub color_range: Option<String>,
        pub r_frame_rate: Option<String>,
        pub avg_frame_rate: Option<String>,
        pub duration: Option<String>,
        pub bit_rate: Option<String>,
        pub sample_rate: Option<String>,
        pub channels: Option<u32>,
        #[serde(default)]
        pub disposition: Disposition,
        #[serde(default)]
        pub tags: HashMap<String, String>,
        #[serde(default)]
        pub side_data_list: Vec<SideData>,
    }

    impl Stream {
        pub fn codec(&self) -> String {
            self.codec_name
                .clone()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "unknown".to_owned())
        }

        pub fn language(&self) -> Option<String> {
            self.tags
                .get("language")
                .map(|l| l.trim())
                .filter(|l| !l.is_empty() && *l != "und")
                .map(str::to_owned)
        }
    }

    #[derive(Debug, Default, Deserialize)]
    pub struct Disposition {
        #[serde(default)]
        pub attached_pic: u8,
        #[serde(default)]
        pub timed_thumbnails: u8,
    }

    impl Disposition {
        /// Cover-Bild oder Vorschaubilder statt echtem Video.
        pub fn is_cover(&self) -> bool {
            self.attached_pic != 0 || self.timed_thumbnails != 0
        }
    }

    #[derive(Debug, Deserialize)]
    pub struct SideData {
        pub side_data_type: Option<String>,
        // Mastering display: fractions like "34000/50000" (ffprobe >= 4.x).
        pub red_x: Option<Number>,
        pub red_y: Option<Number>,
        pub green_x: Option<Number>,
        pub green_y: Option<Number>,
        pub blue_x: Option<Number>,
        pub blue_y: Option<Number>,
        pub white_point_x: Option<Number>,
        pub white_point_y: Option<Number>,
        pub min_luminance: Option<Number>,
        pub max_luminance: Option<Number>,
        // Content light level: plain numbers.
        pub max_content: Option<Number>,
        pub max_average: Option<Number>,
    }

    /// Side-data value: ffprobe prints fractions as strings and levels as numbers.
    #[derive(Debug, Deserialize)]
    #[serde(untagged)]
    pub enum Number {
        Text(String),
        Value(f64),
    }
}

fn parse_u64(value: Option<&str>) -> Option<u64> {
    value?.trim().parse().ok()
}

fn parse_f64(value: Option<&str>) -> Option<f64> {
    value?
        .trim()
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v >= 0.0)
}

/// `"34000/50000"` → 0.68, `"5/10000"`, plain `"1000"` or a JSON number; zero is allowed.
/// Negative, non-finite or zero-denominator values → `None`.
fn parse_fraction(value: &ffprobe_json::Number) -> Option<f64> {
    let v = match value {
        ffprobe_json::Number::Value(v) => *v,
        ffprobe_json::Number::Text(t) => match t.split_once('/') {
            Some((n, d)) => n.trim().parse::<f64>().ok()? / d.trim().parse::<f64>().ok()?,
            None => t.trim().parse::<f64>().ok()?,
        },
    };
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// `"30000/1001"` → 29.97; `"0/0"` → `None`.
fn parse_rate(value: Option<&str>) -> Option<f64> {
    let (num, den) = value?.split_once('/')?;
    let num: f64 = num.trim().parse().ok()?;
    let den: f64 = den.trim().parse().ok()?;
    let rate = num / den;
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

/// Matroska-`DURATION`-Tag `"00:00:02.001000000"` → 2.001.
fn parse_timestamp(value: &str) -> Option<f64> {
    let mut parts = value.trim().split(':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let total =
        h.parse::<f64>().ok()? * 3600.0 + m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?;
    (total.is_finite() && total >= 0.0).then_some(total)
}

/// Bit je Farbkomponente aus dem ffmpeg-Pixelformat, z. B. `yuv420p10le` → 10.
fn bit_depth_from_pix_fmt(pix_fmt: &str) -> Option<u8> {
    let name = pix_fmt.trim().to_ascii_lowercase();
    let name = name
        .strip_suffix("le")
        .or_else(|| name.strip_suffix("be"))
        .unwrap_or(&name);

    // Semi-planare Formate: p010/p012/p016, p210, p410 …, nv12/nv16/nv21/nv24 (8 Bit).
    if let Some(rest) = name.strip_prefix('p') {
        if rest.len() == 3 && rest.bytes().all(|b| b.is_ascii_digit()) {
            return rest[1..].parse().ok();
        }
    }
    if name.starts_with("nv") {
        return Some(8);
    }
    // Gepackte RGB-Formate geben Bit je Pixel an.
    match name {
        "rgb48" | "bgr48" | "rgba64" | "bgra64" => return Some(16),
        "x2rgb10" | "x2bgr10" | "v30x" | "xv30" | "y210" => return Some(10),
        "xv36" | "y212" => return Some(12),
        _ => {}
    }
    if [
        "rgb", "bgr", "argb", "abgr", "0rgb", "0bgr", "rgb0", "bgr0", "pal8", "monob", "monow",
    ]
    .iter()
    .any(|p| name.starts_with(p))
    {
        return Some(8);
    }
    // Planare Formate: yuv420p10, yuva444p12, gbrp16, gray10 …
    let digits_start = name
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |i| i + 1);
    let (stem, digits) = name.split_at(digits_start);
    if !digits.is_empty() && (stem.ends_with('p') || stem.starts_with("gray")) {
        return digits.parse().ok();
    }
    if [
        "yuv", "yuvj", "yuva", "gbr", "gray", "uyvy", "yuyv", "yvyu", "uyyvyy",
    ]
    .iter()
    .any(|p| name.starts_with(p))
    {
        return Some(8);
    }
    None
}

fn detect_hdr(video: &ffprobe_json::Stream) -> HdrFormat {
    let has_side_data = |needle: &str| {
        video.side_data_list.iter().any(|sd| {
            sd.side_data_type
                .as_deref()
                .is_some_and(|t| t.contains(needle))
        })
    };
    if has_side_data("DOVI configuration record") {
        return HdrFormat::DolbyVision;
    }
    match video.color_transfer.as_deref() {
        Some("smpte2084") if has_side_data("SMPTE2094-40") => HdrFormat::Hdr10Plus,
        Some("smpte2084") => HdrFormat::Hdr10,
        Some("arib-std-b67") => HdrFormat::Hlg,
        _ => HdrFormat::Sdr,
    }
}

/// Unbekannte Codecs gelten als Bild-Untertitel, weil sie sich nicht sicher
/// nach `mov_text` wandeln lassen.
fn subtitle_kind(codec: &str) -> SubtitleKind {
    const TEXT: &[&str] = &[
        "subrip",
        "srt",
        "ass",
        "ssa",
        "mov_text",
        "webvtt",
        "text",
        "ttml",
        "microdvd",
        "subviewer",
        "subviewer1",
        "jacosub",
        "sami",
        "realtext",
        "pjs",
        "mpl2",
        "vplayer",
        "stl",
        "eia_608",
    ];
    if TEXT.contains(&codec) {
        SubtitleKind::Text
    } else {
        SubtitleKind::Image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H264_MP4: &str = include_str!("../tests/fixtures/probe/h264_mp4.json");
    const HEVC_HDR_MKV: &str = include_str!("../tests/fixtures/probe/hevc_10bit_hdr_mkv.json");
    const HEVC_HDR10_MASTERING_MKV: &str =
        include_str!("../tests/fixtures/probe/hevc_hdr10_mastering_mkv.json");
    const AV1_MP4: &str = include_str!("../tests/fixtures/probe/av1_mp4.json");
    const VP9_WEBM: &str = include_str!("../tests/fixtures/probe/vp9_webm.json");
    const AUDIO_ONLY: &str = include_str!("../tests/fixtures/probe/audio_only_m4a.json");
    const BROKEN_STDOUT: &str = include_str!("../tests/fixtures/probe/broken_mp4.stdout.json");
    const BROKEN_STDERR: &str = include_str!("../tests/fixtures/probe/broken_mp4.stderr.txt");

    const VIDEO_FIXTURES: [(&str, &str); 5] = [
        ("h264_mp4", H264_MP4),
        ("hevc_10bit_hdr_mkv", HEVC_HDR_MKV),
        ("hevc_hdr10_mastering_mkv", HEVC_HDR10_MASTERING_MKV),
        ("av1_mp4", AV1_MP4),
        ("vp9_webm", VP9_WEBM),
    ];

    fn parse(json: &str) -> Result<ProbeInfo, ProbeError> {
        parse_probe_json(json.as_bytes())
    }

    #[test]
    fn best_audio_stream_and_video_bit_rate() {
        let audio = |channels, bitrate| AudioStream {
            codec: "aac".into(),
            channels,
            bitrate,
            sample_rate: None,
            language: None,
        };
        let mut p = parse(H264_MP4).unwrap();
        p.bitrate = Some(5_000_000);
        p.audio_streams = vec![audio(Some(2), Some(128_000)), audio(Some(6), Some(384_000))];
        let best = p.best_audio_stream().unwrap();
        assert_eq!((best.channels, best.bitrate), (Some(6), Some(384_000)));
        assert_eq!(p.video_bit_rate(), Some(4_488_000));
        // Same channels: higher bit rate wins; unknown counts as 0.
        p.audio_streams = vec![audio(Some(2), Some(192_000)), audio(Some(2), None)];
        assert_eq!(p.best_audio_stream().unwrap().bitrate, Some(192_000));
        // Streams without bit rate count 0.
        p.audio_streams = vec![audio(Some(2), None)];
        assert_eq!(p.video_bit_rate(), Some(5_000_000));
        // Audio >= total: nothing left.
        p.audio_streams = vec![audio(Some(2), Some(5_000_000))];
        assert_eq!(p.video_bit_rate(), None);
        // No total.
        p.bitrate = None;
        assert_eq!(p.video_bit_rate(), None);
        p.audio_streams.clear();
        assert!(p.best_audio_stream().is_none());
    }

    #[test]
    fn bits_per_pixel_needs_bit_rate_and_frame_rate() {
        let mut p = parse(H264_MP4).unwrap();
        p.width = 1920;
        p.height = 1080;
        p.fps = Some(25.0);
        p.bitrate = Some(10_368_000);
        p.audio_streams.clear();
        // 10_368_000 / (1920 * 1080 * 25) = 0.2
        assert_close(p.bits_per_pixel(), 0.2);
        p.fps = Some(0.0);
        assert_eq!(p.bits_per_pixel(), None);
        p.fps = None;
        assert_eq!(p.bits_per_pixel(), None);
        p.fps = Some(25.0);
        p.bitrate = None;
        assert_eq!(p.bits_per_pixel(), None);
        p.bitrate = Some(10_368_000);
        p.width = 0;
        assert_eq!(p.bits_per_pixel(), None);
    }

    /// Fixture als JSON-Wert laden, verändern und parsen.
    fn parse_modified(
        json: &str,
        modify: impl FnOnce(&mut serde_json::Value),
    ) -> Result<ProbeInfo, ProbeError> {
        let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
        modify(&mut value);
        parse(&value.to_string())
    }

    fn ok_output(stdout: &str) -> RawProbeOutput {
        RawProbeOutput {
            success: true,
            exit_code: Some(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: String::new(),
        }
    }

    struct FakeRunner(RawProbeOutput);

    impl ProbeRunner for FakeRunner {
        async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
            Ok(self.0.clone())
        }
    }

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("value present");
        assert!((actual - expected).abs() < 1e-3, "{actual} != {expected}");
    }

    /// Validator für `schemas/defs/probe-info.schema.json`; alle `defs` sind
    /// registriert, damit die relativen `$ref`s aufgelöst werden.
    fn probe_info_validator() -> jsonschema::Validator {
        const BASE: &str = "https://schemas.video-pipeline.invalid/defs/";
        let defs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas/defs");
        let mut registry = jsonschema::Registry::new();
        for entry in std::fs::read_dir(&defs).expect("read schemas/defs") {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            if !name.ends_with(".schema.json") {
                continue;
            }
            let schema: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            registry = registry.add(format!("{BASE}{name}"), schema).unwrap();
        }
        let registry = registry.prepare().unwrap();
        jsonschema::options()
            .with_registry(&registry)
            .build(&serde_json::json!({ "$ref": format!("{BASE}probe-info.schema.json") }))
            .unwrap()
    }

    fn assert_schema_valid(validator: &jsonschema::Validator, name: &str, info: &ProbeInfo) {
        let value = serde_json::to_value(info).unwrap();
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|e| format!("{} at {}", e, e.instance_path()))
            .collect();
        assert!(errors.is_empty(), "{name}: {errors:#?}\n{value:#}");
    }

    #[test]
    fn h264_mp4() {
        let info = parse(H264_MP4).unwrap();
        assert_eq!(info.container, "mov,mp4,m4a,3gp,3g2,mj2");
        assert_eq!(info.video_codec, "h264");
        assert_eq!(info.audio_codecs(), ["aac", "aac"]);
        assert_eq!((info.width, info.height), (320, 240));
        assert_close(info.fps, 30000.0 / 1001.0);
        assert_eq!(info.bit_depth, Some(8));
        assert_eq!(info.hdr, HdrFormat::Sdr);
        assert_close(Some(info.duration_s), 2.002);
        assert_eq!(info.bitrate, Some(507_744));
        assert_eq!(info.size_bytes, 127_063);

        assert_eq!(
            info.audio_streams,
            [
                AudioStream {
                    codec: "aac".into(),
                    channels: Some(2),
                    bitrate: Some(127_955),
                    sample_rate: Some(48_000),
                    language: Some("deu".into()),
                },
                AudioStream {
                    codec: "aac".into(),
                    channels: Some(1),
                    bitrate: Some(68_820),
                    sample_rate: Some(44_100),
                    language: Some("eng".into()),
                },
            ]
        );
        assert_eq!(
            info.subtitle_streams,
            [SubtitleStream {
                codec: "mov_text".into(),
                kind: SubtitleKind::Text,
                language: Some("deu".into()),
            }]
        );
    }

    #[test]
    fn hevc_10bit_hdr_mkv() {
        let info = parse(HEVC_HDR_MKV).unwrap();
        assert_eq!(info.container, "matroska,webm");
        assert_eq!(info.video_codec, "hevc");
        assert_eq!(info.bit_depth, Some(10));
        assert_eq!(info.hdr, HdrFormat::Hdr10);
        assert_eq!((info.width, info.height), (640, 360));
        assert_close(info.fps, 25.0);
        assert_close(Some(info.duration_s), 2.001);
        assert_eq!(info.audio_codecs(), ["ac3"]);
        assert_eq!(info.audio_streams[0].channels, Some(6));

        let subs: Vec<_> = info
            .subtitle_streams
            .iter()
            .map(|s| (s.codec.as_str(), s.kind, s.language.as_deref()))
            .collect();
        assert_eq!(
            subs,
            [
                ("subrip", SubtitleKind::Text, Some("eng")),
                ("hdmv_pgs_subtitle", SubtitleKind::Image, Some("ger")),
            ]
        );
    }

    #[test]
    fn av1_mp4() {
        let info = parse(AV1_MP4).unwrap();
        assert_eq!(info.video_codec, "av1");
        assert_eq!(info.bit_depth, Some(10));
        assert_eq!(info.hdr, HdrFormat::Sdr);
        assert_eq!((info.width, info.height), (1280, 720));
        assert_close(info.fps, 24.0);
        assert_eq!(info.audio_codecs(), ["opus"]);
        // `und` gilt als unbekannte Sprache.
        assert_eq!(info.audio_streams[0].language, None);
    }

    #[test]
    fn vp9_webm() {
        let info = parse(VP9_WEBM).unwrap();
        assert_eq!(info.container, "matroska,webm");
        assert_eq!(info.video_codec, "vp9");
        assert_eq!(info.bit_depth, Some(8));
        assert_eq!(info.audio_codecs(), ["opus"]);
        assert_eq!(info.audio_streams[0].bitrate, None);
        assert_close(Some(info.duration_s), 1.008);
        assert!(info.subtitle_streams.is_empty());
    }

    #[test]
    fn audio_only_is_no_video() {
        let err = parse(AUDIO_ONLY).unwrap_err();
        assert!(matches!(err, ProbeError::NoVideoStream), "{err:?}");
    }

    #[test]
    fn cover_art_is_no_video() {
        let err = parse_modified(AUDIO_ONLY, |v| {
            v["streams"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "index": 1,
                    "codec_name": "mjpeg",
                    "codec_type": "video",
                    "width": 500,
                    "height": 500,
                    "pix_fmt": "yuvj420p",
                    "disposition": { "default": 0, "attached_pic": 1 }
                }));
        })
        .unwrap_err();
        assert!(matches!(err, ProbeError::NoVideoStream), "{err:?}");
    }

    #[test]
    fn broken_file_is_process_failure() {
        let raw = RawProbeOutput {
            success: false,
            exit_code: Some(1),
            stdout: BROKEN_STDOUT.as_bytes().to_vec(),
            stderr: BROKEN_STDERR.trim().to_owned(),
        };
        match parse_probe_output(&raw).unwrap_err() {
            ProbeError::ProcessFailed { exit_code, stderr } => {
                assert_eq!(exit_code, Some(1));
                assert!(stderr.contains("moov atom not found"), "{stderr}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn invalid_json() {
        for input in ["not json", "", BROKEN_STDOUT, r#"{"streams": []}"#] {
            let err = parse_probe_output(&ok_output(input)).unwrap_err();
            assert!(
                matches!(err, ProbeError::InvalidJson(_)),
                "{input:?}: {err:?}"
            );
        }
    }

    #[test]
    fn missing_required_fields() {
        type Modify = fn(&mut serde_json::Value);
        let cases: [(&str, Modify); 6] = [
            ("width", |v| {
                v["streams"][0].as_object_mut().unwrap().remove("width");
            }),
            ("height", |v| v["streams"][0]["height"] = 0.into()),
            ("size_bytes", |v| {
                v["format"].as_object_mut().unwrap().remove("size");
            }),
            ("container", |v| v["format"]["format_name"] = "".into()),
            ("duration_s", |v| {
                v["format"].as_object_mut().unwrap().remove("duration");
                v["streams"][0].as_object_mut().unwrap().remove("duration");
            }),
            ("duration_s", |v| v["format"]["duration"] = "N/A".into()),
        ];
        for (field, modify) in cases {
            // H.264-Fixture: Dauer auch am Stream, daher dort beides entfernen.
            match parse_modified(H264_MP4, |v| {
                modify(v);
                if field == "duration_s" {
                    v["streams"][0].as_object_mut().unwrap().remove("duration");
                }
            }) {
                Err(ProbeError::MissingField(f)) => assert_eq!(f, field),
                other => panic!("{field}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn hlg_dolby_vision_and_hdr10_plus() {
        let hdr = |transfer: &str, side_data: &[&str]| {
            parse_modified(HEVC_HDR_MKV, |v| {
                v["streams"][0]["color_transfer"] = transfer.into();
                v["streams"][0]["side_data_list"] = side_data
                    .iter()
                    .map(|t| serde_json::json!({ "side_data_type": t }))
                    .collect();
            })
            .unwrap()
            .hdr
        };
        assert_eq!(hdr("arib-std-b67", &[]), HdrFormat::Hlg);
        assert_eq!(hdr("bt709", &[]), HdrFormat::Sdr);
        assert_eq!(
            hdr("smpte2084", &["Mastering display metadata"]),
            HdrFormat::Hdr10
        );
        assert_eq!(
            hdr("smpte2084", &["HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"]),
            HdrFormat::Hdr10Plus
        );
        assert_eq!(
            hdr("smpte2084", &["DOVI configuration record"]),
            HdrFormat::DolbyVision
        );
    }

    #[test]
    fn duration_falls_back_to_stream_values() {
        let info = parse_modified(HEVC_HDR_MKV, |v| {
            v["format"].as_object_mut().unwrap().remove("duration");
        })
        .unwrap();
        // Matroska: nur `tags.DURATION` am Stream.
        assert_close(Some(info.duration_s), 2.001);

        let info = parse_modified(H264_MP4, |v| {
            v["format"].as_object_mut().unwrap().remove("duration");
        })
        .unwrap();
        assert_close(Some(info.duration_s), 2.002);
    }

    #[test]
    fn fps_falls_back_to_r_frame_rate() {
        let info = parse_modified(VP9_WEBM, |v| {
            v["streams"][0]["avg_frame_rate"] = "0/0".into();
            v["streams"][0]["r_frame_rate"] = "60/1".into();
        })
        .unwrap();
        assert_close(info.fps, 60.0);
    }

    #[test]
    fn bit_depths() {
        let cases = [
            ("yuv420p", Some(8)),
            ("yuvj420p", Some(8)),
            ("yuv420p10le", Some(10)),
            ("yuv422p10be", Some(10)),
            ("yuv444p12le", Some(12)),
            ("yuva444p16le", Some(16)),
            ("gbrp10le", Some(10)),
            ("gray", Some(8)),
            ("gray10le", Some(10)),
            ("nv12", Some(8)),
            ("p010le", Some(10)),
            ("p016le", Some(16)),
            ("rgb24", Some(8)),
            ("bgra", Some(8)),
            ("rgb48le", Some(16)),
            ("x2rgb10le", Some(10)),
            ("weird", None),
        ];
        for (pix_fmt, expected) in cases {
            assert_eq!(bit_depth_from_pix_fmt(pix_fmt), expected, "{pix_fmt}");
        }
    }

    #[test]
    fn rates_and_timestamps() {
        assert_eq!(parse_rate(Some("0/0")), None);
        assert_eq!(parse_rate(Some("25")), None);
        assert_close(parse_rate(Some("24000/1001")), 23.976);
        assert_close(parse_timestamp("01:02:03.5"), 3723.5);
        assert_eq!(parse_timestamp("garbage"), None);
    }

    fn push_stream(v: &mut serde_json::Value, stream: serde_json::Value) {
        v["streams"].as_array_mut().unwrap().push(stream);
    }

    fn cover_stream() -> serde_json::Value {
        serde_json::json!({
            "codec_name": "mjpeg", "codec_type": "video", "width": 500, "height": 500,
            "disposition": { "default": 0, "attached_pic": 1 }
        })
    }

    #[test]
    fn plain_file_reports_zero_extras() {
        let info = parse(H264_MP4).unwrap();
        assert_eq!(info.cover_art, Some(false));
        assert_eq!(info.extra_video_streams, Some(0));
        assert_eq!(info.attachment_count, Some(0));
    }

    #[test]
    fn mkv_with_cover_and_font_attachment() {
        let validator = probe_info_validator();
        let info = parse_modified(HEVC_HDR_MKV, |v| {
            push_stream(v, cover_stream());
            push_stream(
                v,
                serde_json::json!({ "codec_name": "ttf", "codec_type": "attachment" }),
            );
        })
        .unwrap();
        assert_eq!(info.cover_art, Some(true));
        assert_eq!(info.extra_video_streams, Some(0));
        assert_eq!(info.attachment_count, Some(1));
        assert_schema_valid(&validator, "mkv_cover_attachment", &info);
    }

    #[test]
    fn mp4_with_cover() {
        let info = parse_modified(H264_MP4, |v| push_stream(v, cover_stream())).unwrap();
        assert_eq!(info.cover_art, Some(true));
        assert_eq!(info.extra_video_streams, Some(0));
        assert_eq!(info.attachment_count, Some(0));
    }

    #[test]
    fn two_video_streams() {
        let info = parse_modified(H264_MP4, |v| {
            push_stream(
                v,
                serde_json::json!({
                    "codec_name": "h264", "codec_type": "video", "width": 640, "height": 360,
                    "disposition": { "default": 0 }
                }),
            );
        })
        .unwrap();
        assert_eq!(info.extra_video_streams, Some(1));
        assert_eq!(info.cover_art, Some(false));
    }

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    #[test]
    fn hdr10_mastering_and_content_light() {
        let info = parse(HEVC_HDR10_MASTERING_MKV).unwrap();
        assert_eq!(info.hdr, HdrFormat::Hdr10);
        assert_eq!(
            info.color,
            Some(ColorInfo {
                primaries: Some("bt2020".into()),
                transfer: Some("smpte2084".into()),
                matrix: Some("bt2020nc".into()),
                range: Some("tv".into()),
            })
        );
        let md = info.mastering_display.expect("mastering display");
        approx(md.red_x, 0.708);
        approx(md.red_y, 0.292);
        approx(md.green_x, 0.17);
        approx(md.green_y, 0.797);
        approx(md.blue_x, 0.131);
        approx(md.blue_y, 0.046);
        approx(md.white_x, 0.3127);
        approx(md.white_y, 0.329);
        approx(md.min_luminance, 0.005);
        approx(md.max_luminance, 1000.0);
        assert_eq!(
            info.content_light,
            Some(ContentLight {
                max_cll: 1000,
                max_fall: 400
            })
        );
        assert_eq!(info.vfr, Some(false));
    }

    #[test]
    fn hdr_without_side_data_has_color_but_no_mastering() {
        let info = parse(HEVC_HDR_MKV).unwrap();
        assert_eq!(info.color.unwrap().primaries.as_deref(), Some("bt2020"));
        assert_eq!(info.mastering_display, None);
        assert_eq!(info.content_light, None);
    }

    #[test]
    fn sdr_without_color_metadata() {
        // The H.264 fixture carries no color_* fields.
        let info = parse(H264_MP4).unwrap();
        assert_eq!(info.color, None);
        assert_eq!(info.mastering_display, None);
        assert_eq!(info.content_light, None);

        // `unknown` values are dropped; if nothing is left, `color` is `None`.
        let all_unknown = parse_modified(HEVC_HDR_MKV, |v| {
            for k in [
                "color_primaries",
                "color_transfer",
                "color_space",
                "color_range",
            ] {
                v["streams"][0][k] = "unknown".into();
            }
        })
        .unwrap();
        assert_eq!(all_unknown.color, None);

        let partial = parse_modified(HEVC_HDR_MKV, |v| {
            v["streams"][0]["color_primaries"] = "unknown".into();
            v["streams"][0]["color_space"] = "".into();
        })
        .unwrap();
        let color = partial.color.unwrap();
        assert_eq!(color.primaries, None);
        assert_eq!(color.matrix, None);
        assert_eq!(color.transfer.as_deref(), Some("smpte2084"));
        assert_eq!(color.range.as_deref(), Some("tv"));
    }

    #[test]
    fn incomplete_mastering_display_is_none() {
        let cases: [(&str, serde_json::Value); 4] = [
            ("missing", serde_json::Value::Null),
            ("bad fraction", "abc/def".into()),
            ("zero denominator", "1/0".into()),
            ("out of range", "60000/50000".into()),
        ];
        for (name, value) in cases {
            let info = parse_modified(HEVC_HDR10_MASTERING_MKV, |v| {
                let md = &mut v["streams"][0]["side_data_list"][0];
                if value.is_null() {
                    md.as_object_mut().unwrap().remove("white_point_y");
                } else {
                    md["white_point_y"] = value.clone();
                }
            })
            .unwrap();
            assert_eq!(info.mastering_display, None, "{name}");
            // Content light is independent of the mastering display.
            assert!(info.content_light.is_some(), "{name}");
        }
        // Zero is a valid luminance.
        let zero = parse_modified(HEVC_HDR10_MASTERING_MKV, |v| {
            v["streams"][0]["side_data_list"][0]["min_luminance"] = "0/10000".into();
        })
        .unwrap();
        assert_eq!(zero.mastering_display.unwrap().min_luminance, 0.0);
    }

    #[test]
    fn vfr_detection() {
        let vfr = |r: Option<&str>, a: Option<&str>| {
            parse_modified(H264_MP4, |v| {
                let s = &mut v["streams"][0];
                for (k, val) in [("r_frame_rate", r), ("avg_frame_rate", a)] {
                    match val {
                        Some(x) => s[k] = x.into(),
                        None => {
                            s.as_object_mut().unwrap().remove(k);
                        }
                    }
                }
            })
            .unwrap()
            .vfr
        };
        assert_eq!(vfr(Some("30/1"), Some("24000/1001")), Some(true));
        assert_eq!(vfr(Some("30000/1001"), Some("30000/1001")), Some(false));
        // 25 vs 24.975: deviation below 1 %.
        assert_eq!(vfr(Some("25/1"), Some("2997/120")), Some(false));
        assert_eq!(vfr(Some("30/1"), None), None);
        assert_eq!(vfr(Some("30/1"), Some("0/0")), None);
    }

    #[test]
    fn old_events_without_new_fields_deserialize_to_none() {
        let info = parse(H264_MP4).unwrap();
        let mut v = serde_json::to_value(&info).unwrap();
        for k in [
            "cover_art",
            "extra_video_streams",
            "attachment_count",
            "color",
            "mastering_display",
            "content_light",
            "vfr",
        ] {
            v.as_object_mut().unwrap().remove(k);
        }
        let old: ProbeInfo = serde_json::from_value(v).unwrap();
        assert_eq!(old.cover_art, None);
        assert_eq!(old.extra_video_streams, None);
        assert_eq!(old.attachment_count, None);
        assert_eq!(old.color, None);
        assert_eq!(old.mastering_display, None);
        assert_eq!(old.content_light, None);
        assert_eq!(old.vfr, None);
    }

    #[test]
    fn serialized_output_matches_schema() {
        let validator = probe_info_validator();
        for (name, json) in VIDEO_FIXTURES {
            let info = parse(json).unwrap();
            assert_schema_valid(&validator, name, &info);
            let back: ProbeInfo =
                serde_json::from_value(serde_json::to_value(&info).unwrap()).unwrap();
            assert_eq!(back, info, "{name}: roundtrip");
        }
        // Alle HDR-Varianten und eine Datei ohne optionale Angaben.
        for transfer in ["arib-std-b67", "smpte2084"] {
            for side_data in ["DOVI configuration record", "SMPTE2094-40", "other"] {
                let info = parse_modified(HEVC_HDR_MKV, |v| {
                    v["streams"][0]["color_transfer"] = transfer.into();
                    v["streams"][0]["side_data_list"] =
                        serde_json::json!([{ "side_data_type": side_data }]);
                })
                .unwrap();
                assert_schema_valid(&validator, transfer, &info);
            }
        }
        let minimal = parse_modified(VP9_WEBM, |v| {
            v["format"].as_object_mut().unwrap().remove("bit_rate");
            let video = v["streams"][0].as_object_mut().unwrap();
            for key in ["pix_fmt", "avg_frame_rate", "r_frame_rate"] {
                video.remove(key);
            }
            v["streams"][1] = serde_json::json!({ "codec_type": "audio", "codec_name": "" });
        })
        .unwrap();
        assert_eq!(minimal.fps, None);
        assert_eq!(minimal.bit_depth, None);
        assert_eq!(minimal.bitrate, None);
        assert_schema_valid(&validator, "minimal", &minimal);
        let value = serde_json::to_value(&minimal).unwrap();
        assert!(
            value.get("fps").is_none(),
            "optional fields are omitted, not null"
        );
        assert_eq!(
            value["audio_streams"],
            serde_json::json!([{ "codec": "unknown" }])
        );
    }

    #[test]
    fn schema_rejects_foreign_shapes() {
        // Gegenprobe: Der Validator erkennt die Abweichungen, die das Review fand.
        let validator = probe_info_validator();
        let mut value = serde_json::to_value(parse(H264_MP4).unwrap()).unwrap();
        assert!(validator.is_valid(&value));
        value["hdr"] = "hdr10_plus".into();
        assert!(!validator.is_valid(&value));
        value["hdr"] = serde_json::Value::Null;
        assert!(!validator.is_valid(&value));
        value["hdr"] = "sdr".into();
        value["pix_fmt"] = "yuv420p".into();
        assert!(!validator.is_valid(&value));
    }

    #[tokio::test]
    async fn prober_uses_runner() {
        let prober = Prober::new(FakeRunner(ok_output(AV1_MP4)));
        let info = prober
            .probe(Path::new("/data/work/1/av1.mp4"))
            .await
            .unwrap();
        assert_eq!(info.video_codec, "av1");

        let failing = Prober::new(FakeRunner(RawProbeOutput {
            success: false,
            exit_code: Some(1),
            stdout: BROKEN_STDOUT.as_bytes().to_vec(),
            stderr: "boom".to_owned(),
        }));
        let err = failing.probe(Path::new("x.mp4")).await.unwrap_err();
        assert!(matches!(err, ProbeError::ProcessFailed { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn missing_binary_is_spawn_error() {
        let runner = FfprobeRunner::new().with_binary("/nonexistent/ffprobe");
        let err = Prober::new(runner)
            .probe(Path::new("x.mp4"))
            .await
            .unwrap_err();
        assert!(matches!(err, ProbeError::Spawn { .. }), "{err:?}");
    }
}
