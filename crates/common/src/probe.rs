//! `ffprobe`-Wrapper und Metadatenmodell (Design-Doc 5.2, 6.1, 6.6, 8.2).
//!
//! `ffprobe` wird als externer Prozess aufgerufen
//! (`ffprobe -v error -print_format json -show_format -show_streams <datei>`).
//! Der Aufruf steckt hinter [`ProbeRunner`], damit Tests ohne `ffprobe` laufen;
//! das Parsing ([`parse_probe_output`]) ist eine reine Funktion.
//!
//! Die flachen Felder von [`ProbeInfo`] entsprechen den `src_*`- bzw.
//! Ergebnis-Spalten der Tabelle `videos` (Design-Doc 8.2) ohne Präfix und damit
//! `schemas/defs/probe-info`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Fehler beim Ermitteln der Metadaten einer Datei.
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
        parse_probe_output(&raw, Some(path))
    }
}

/// Wertet die Ausgabe eines `ffprobe`-Laufs aus.
///
/// `path` dient nur als Hinweis für den Containernamen (Dateiendung).
pub fn parse_probe_output(
    raw: &RawProbeOutput,
    path: Option<&Path>,
) -> Result<ProbeInfo, ProbeError> {
    if !raw.success {
        return Err(ProbeError::ProcessFailed {
            exit_code: raw.exit_code,
            stderr: raw.stderr.clone(),
        });
    }
    parse_probe_json(&raw.stdout, path)
}

/// Wertet das JSON von `ffprobe -print_format json -show_format -show_streams` aus.
pub fn parse_probe_json(json: &[u8], path: Option<&Path>) -> Result<ProbeInfo, ProbeError> {
    let raw: ffprobe_json::Output = serde_json::from_slice(json)?;
    ProbeInfo::from_ffprobe(raw, path)
}

/// HDR-Verfahren eines Videostreams. `None` in [`ProbeInfo::hdr`] bedeutet SDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrFormat {
    /// PQ (SMPTE ST 2084) mit statischen Metadaten.
    Hdr10,
    /// PQ mit dynamischen Metadaten nach SMPTE ST 2094-40.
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

/// Audiospur.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioStream {
    /// Stream-Index in der Datei.
    pub index: u32,
    pub codec: String,
    pub channels: Option<u32>,
    pub channel_layout: Option<String>,
    /// Bit/s, sofern bekannt.
    pub bitrate: Option<u64>,
    /// ISO-639-Sprachcode; `und` wird zu `None`.
    pub language: Option<String>,
    pub default: bool,
}

/// Untertitelspur.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleStream {
    pub index: u32,
    pub codec: String,
    pub kind: SubtitleKind,
    pub language: Option<String>,
    pub default: bool,
    pub forced: bool,
}

/// Technische Metadaten einer Videodatei.
///
/// Die flachen Felder entsprechen Design-Doc 8.2 (`src_container`, `src_video_codec`,
/// `src_audio_codecs`, `src_size_bytes`, `src_bitrate`, `src_width`, `src_height`,
/// `src_fps`, `src_bit_depth`, `src_hdr`, `duration_s`) ohne `src_`-Präfix.
/// Gewertet wird der erste Videostream, der kein Cover-Bild ist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeInfo {
    /// Normalisierter Container, z. B. `mp4`, `mov`, `mkv`, `webm`, `avi`.
    pub container: String,
    pub video_codec: String,
    /// Codecs aller Audiospuren in Dateireihenfolge.
    pub audio_codecs: Vec<String>,
    pub size_bytes: Option<u64>,
    /// Gesamtbitrate in Bit/s.
    pub bitrate: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    /// Bit je Farbkomponente, aus `pix_fmt` abgeleitet.
    pub bit_depth: Option<u8>,
    /// `None` = SDR.
    pub hdr: Option<HdrFormat>,
    pub duration_s: Option<f64>,
    /// Roher `format_name` von ffprobe, z. B. `mov,mp4,m4a,3gp,3g2,mj2`.
    pub format_name: String,
    pub pix_fmt: Option<String>,
    pub audio_streams: Vec<AudioStream>,
    pub subtitle_streams: Vec<SubtitleStream>,
}

impl ProbeInfo {
    fn from_ffprobe(raw: ffprobe_json::Output, path: Option<&Path>) -> Result<Self, ProbeError> {
        let format = raw.format;
        let video = raw
            .streams
            .iter()
            .find(|s| s.codec_type.as_deref() == Some("video") && !s.disposition.is_cover())
            .ok_or(ProbeError::NoVideoStream)?;

        let audio_streams: Vec<AudioStream> = raw
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("audio"))
            .map(|s| AudioStream {
                index: s.index,
                codec: s.codec(),
                channels: s.channels,
                channel_layout: s.channel_layout.clone(),
                bitrate: parse_u64(s.bit_rate.as_deref()),
                language: s.language(),
                default: s.disposition.default != 0,
            })
            .collect();

        let subtitle_streams = raw
            .streams
            .iter()
            .filter(|s| s.codec_type.as_deref() == Some("subtitle"))
            .map(|s| {
                let codec = s.codec();
                SubtitleStream {
                    index: s.index,
                    kind: subtitle_kind(&codec),
                    codec,
                    language: s.language(),
                    default: s.disposition.default != 0,
                    forced: s.disposition.forced != 0,
                }
            })
            .collect();

        let fps = parse_rate(video.avg_frame_rate.as_deref())
            .or_else(|| parse_rate(video.r_frame_rate.as_deref()));
        let bit_depth = video
            .pix_fmt
            .as_deref()
            .and_then(bit_depth_from_pix_fmt)
            .or_else(|| {
                parse_u64(video.bits_per_raw_sample.as_deref()).and_then(|b| u8::try_from(b).ok())
            });
        let duration_s = parse_f64(format.duration.as_deref())
            .or_else(|| parse_f64(video.duration.as_deref()))
            .or_else(|| video.tags.get("DURATION").and_then(|d| parse_timestamp(d)));

        Ok(Self {
            container: normalize_container(
                &format.format_name,
                path,
                format.tags.get("major_brand").map(String::as_str),
            ),
            video_codec: video.codec(),
            audio_codecs: audio_streams.iter().map(|a| a.codec.clone()).collect(),
            size_bytes: parse_u64(format.size.as_deref()),
            bitrate: parse_u64(format.bit_rate.as_deref()),
            width: video.width,
            height: video.height,
            fps,
            bit_depth,
            hdr: detect_hdr(video),
            duration_s,
            format_name: format.format_name,
            pix_fmt: video.pix_fmt.clone(),
            audio_streams,
            subtitle_streams,
        })
    }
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
        pub format_name: String,
        pub duration: Option<String>,
        pub size: Option<String>,
        pub bit_rate: Option<String>,
        #[serde(default)]
        pub tags: HashMap<String, String>,
    }

    #[derive(Debug, Deserialize)]
    pub struct Stream {
        pub index: u32,
        pub codec_name: Option<String>,
        pub codec_type: Option<String>,
        pub width: Option<u32>,
        pub height: Option<u32>,
        pub pix_fmt: Option<String>,
        pub bits_per_raw_sample: Option<String>,
        pub color_transfer: Option<String>,
        pub r_frame_rate: Option<String>,
        pub avg_frame_rate: Option<String>,
        pub duration: Option<String>,
        pub bit_rate: Option<String>,
        pub channels: Option<u32>,
        pub channel_layout: Option<String>,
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
                .unwrap_or_else(|| "unknown".to_owned())
        }

        pub fn language(&self) -> Option<String> {
            self.tags
                .get("language")
                .filter(|l| !l.is_empty() && l.as_str() != "und")
                .cloned()
        }
    }

    #[derive(Debug, Default, Deserialize)]
    pub struct Disposition {
        #[serde(default)]
        pub default: u8,
        #[serde(default)]
        pub forced: u8,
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

fn detect_hdr(video: &ffprobe_json::Stream) -> Option<HdrFormat> {
    let has_side_data = |needle: &str| {
        video.side_data_list.iter().any(|sd| {
            sd.side_data_type
                .as_deref()
                .is_some_and(|t| t.contains(needle))
        })
    };
    if has_side_data("DOVI configuration record") {
        return Some(HdrFormat::DolbyVision);
    }
    match video.color_transfer.as_deref() {
        Some("smpte2084") if has_side_data("SMPTE2094-40") => Some(HdrFormat::Hdr10Plus),
        Some("smpte2084") => Some(HdrFormat::Hdr10),
        Some("arib-std-b67") => Some(HdrFormat::Hlg),
        _ => None,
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

/// Bildet ffprobes `format_name` (z. B. `matroska,webm`) auf einen einzelnen
/// Containernamen ab; die Dateiendung entscheidet zwischen gleichwertigen Namen.
fn normalize_container(
    format_name: &str,
    path: Option<&Path>,
    major_brand: Option<&str>,
) -> String {
    let names: Vec<&str> = format_name.split(',').map(str::trim).collect();
    let ext = path
        .and_then(Path::extension)
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    if names.contains(&"matroska") {
        return match ext.as_deref() {
            Some("webm") => "webm",
            Some("mka") => "mka",
            _ => "mkv",
        }
        .to_owned();
    }
    if names.contains(&"mov") {
        if let Some(ext) = ext.as_deref() {
            match ext {
                "m4v" => return "mp4".to_owned(),
                e if names.contains(&e) => return e.to_owned(),
                _ => {}
            }
        }
        return match major_brand.map(str::trim) {
            Some("qt") => "mov",
            Some(b) if b.eq_ignore_ascii_case("m4a") => "m4a",
            _ => "mp4",
        }
        .to_owned();
    }
    match ext {
        Some(ext) if names.contains(&ext.as_str()) => ext,
        _ => names.first().copied().unwrap_or_default().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H264_MP4: &str = include_str!("../tests/fixtures/probe/h264_mp4.json");
    const HEVC_HDR_MKV: &str = include_str!("../tests/fixtures/probe/hevc_10bit_hdr_mkv.json");
    const AV1_MP4: &str = include_str!("../tests/fixtures/probe/av1_mp4.json");
    const VP9_WEBM: &str = include_str!("../tests/fixtures/probe/vp9_webm.json");
    const AUDIO_ONLY: &str = include_str!("../tests/fixtures/probe/audio_only_m4a.json");
    const BROKEN_STDOUT: &str = include_str!("../tests/fixtures/probe/broken_mp4.stdout.json");
    const BROKEN_STDERR: &str = include_str!("../tests/fixtures/probe/broken_mp4.stderr.txt");

    fn parse(json: &str, file: &str) -> Result<ProbeInfo, ProbeError> {
        parse_probe_json(json.as_bytes(), Some(Path::new(file)))
    }

    /// Fixture als JSON-Wert laden, verändern und parsen.
    fn parse_modified(
        json: &str,
        file: &str,
        modify: impl FnOnce(&mut serde_json::Value),
    ) -> Result<ProbeInfo, ProbeError> {
        let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
        modify(&mut value);
        parse(&value.to_string(), file)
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

    #[test]
    fn h264_mp4() {
        let info = parse(H264_MP4, "h264.mp4").unwrap();
        assert_eq!(info.container, "mp4");
        assert_eq!(info.format_name, "mov,mp4,m4a,3gp,3g2,mj2");
        assert_eq!(info.video_codec, "h264");
        assert_eq!(info.audio_codecs, ["aac", "aac"]);
        assert_eq!((info.width, info.height), (Some(320), Some(240)));
        assert_close(info.fps, 30000.0 / 1001.0);
        assert_eq!(info.bit_depth, Some(8));
        assert_eq!(info.hdr, None);
        assert_close(info.duration_s, 2.002);
        assert_eq!(info.bitrate, Some(507_744));
        assert_eq!(info.size_bytes, Some(127_063));

        let [stereo, mono] = info.audio_streams.as_slice() else {
            panic!("expected two audio streams");
        };
        assert_eq!(stereo.channels, Some(2));
        assert_eq!(stereo.language.as_deref(), Some("deu"));
        assert_eq!(stereo.bitrate, Some(127_955));
        assert!(stereo.default);
        assert_eq!(mono.channels, Some(1));
        assert_eq!(mono.language.as_deref(), Some("eng"));

        let [sub] = info.subtitle_streams.as_slice() else {
            panic!("expected one subtitle stream");
        };
        assert_eq!(sub.codec, "mov_text");
        assert_eq!(sub.kind, SubtitleKind::Text);
        assert_eq!(sub.language.as_deref(), Some("deu"));
    }

    #[test]
    fn hevc_10bit_hdr_mkv() {
        let info = parse(HEVC_HDR_MKV, "hevc_hdr.mkv").unwrap();
        assert_eq!(info.container, "mkv");
        assert_eq!(info.video_codec, "hevc");
        assert_eq!(info.pix_fmt.as_deref(), Some("yuv420p10le"));
        assert_eq!(info.bit_depth, Some(10));
        assert_eq!(info.hdr, Some(HdrFormat::Hdr10));
        assert_eq!((info.width, info.height), (Some(640), Some(360)));
        assert_close(info.fps, 25.0);
        assert_close(info.duration_s, 2.001);
        assert_eq!(info.audio_codecs, ["ac3"]);
        assert_eq!(info.audio_streams[0].channels, Some(6));
        assert_eq!(
            info.audio_streams[0].channel_layout.as_deref(),
            Some("5.1(side)")
        );

        let kinds: Vec<_> = info
            .subtitle_streams
            .iter()
            .map(|s| (s.codec.as_str(), s.kind, s.forced))
            .collect();
        assert_eq!(
            kinds,
            [
                ("subrip", SubtitleKind::Text, false),
                ("hdmv_pgs_subtitle", SubtitleKind::Image, true),
            ]
        );
    }

    #[test]
    fn av1_mp4() {
        let info = parse(AV1_MP4, "av1.mp4").unwrap();
        assert_eq!(info.container, "mp4");
        assert_eq!(info.video_codec, "av1");
        assert_eq!(info.bit_depth, Some(10));
        assert_eq!(info.hdr, None);
        assert_eq!((info.width, info.height), (Some(1280), Some(720)));
        assert_close(info.fps, 24.0);
        assert_eq!(info.audio_codecs, ["opus"]);
        // `und` gilt als unbekannte Sprache.
        assert_eq!(info.audio_streams[0].language, None);
    }

    #[test]
    fn vp9_webm() {
        let info = parse(VP9_WEBM, "vp9.webm").unwrap();
        assert_eq!(info.container, "webm");
        assert_eq!(info.video_codec, "vp9");
        assert_eq!(info.bit_depth, Some(8));
        assert_eq!(info.audio_codecs, ["opus"]);
        assert_eq!(info.audio_streams[0].bitrate, None);
        assert_close(info.duration_s, 1.008);
        assert!(info.subtitle_streams.is_empty());
    }

    #[test]
    fn audio_only_is_no_video() {
        let err = parse(AUDIO_ONLY, "audio_only.m4a").unwrap_err();
        assert!(matches!(err, ProbeError::NoVideoStream), "{err:?}");
    }

    #[test]
    fn cover_art_is_no_video() {
        let err = parse_modified(AUDIO_ONLY, "song.m4a", |v| {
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
        let err = parse_probe_output(&raw, Some(Path::new("broken.mp4"))).unwrap_err();
        match err {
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
            let err = parse_probe_output(&ok_output(input), None).unwrap_err();
            assert!(
                matches!(err, ProbeError::InvalidJson(_)),
                "{input:?}: {err:?}"
            );
        }
    }

    #[test]
    fn hlg_dolby_vision_and_hdr10_plus() {
        let set_video = |transfer: &str, side_data: &[&str]| {
            let transfer = transfer.to_owned();
            let side_data: Vec<_> = side_data
                .iter()
                .map(|t| serde_json::json!({ "side_data_type": t }))
                .collect();
            move |v: &mut serde_json::Value| {
                v["streams"][0]["color_transfer"] = transfer.into();
                v["streams"][0]["side_data_list"] = side_data.into();
            }
        };
        let hdr = |transfer, side_data| {
            parse_modified(HEVC_HDR_MKV, "x.mkv", set_video(transfer, side_data))
                .unwrap()
                .hdr
        };
        assert_eq!(hdr("arib-std-b67", &[]), Some(HdrFormat::Hlg));
        assert_eq!(hdr("bt709", &[]), None);
        assert_eq!(
            hdr("smpte2084", &["Mastering display metadata"]),
            Some(HdrFormat::Hdr10)
        );
        assert_eq!(
            hdr("smpte2084", &["HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"]),
            Some(HdrFormat::Hdr10Plus)
        );
        assert_eq!(
            hdr("smpte2084", &["DOVI configuration record"]),
            Some(HdrFormat::DolbyVision)
        );
    }

    #[test]
    fn duration_falls_back_to_stream_values() {
        let info = parse_modified(HEVC_HDR_MKV, "x.mkv", |v| {
            v["format"].as_object_mut().unwrap().remove("duration");
        })
        .unwrap();
        // Matroska: nur `tags.DURATION` am Stream.
        assert_close(info.duration_s, 2.001);

        let info = parse_modified(H264_MP4, "x.mp4", |v| {
            v["format"].as_object_mut().unwrap().remove("duration");
        })
        .unwrap();
        assert_close(info.duration_s, 2.002);
    }

    #[test]
    fn fps_falls_back_to_r_frame_rate() {
        let info = parse_modified(VP9_WEBM, "x.webm", |v| {
            v["streams"][0]["avg_frame_rate"] = "0/0".into();
            v["streams"][0]["r_frame_rate"] = "60/1".into();
        })
        .unwrap();
        assert_close(info.fps, 60.0);
    }

    #[test]
    fn container_names() {
        let mov = "mov,mp4,m4a,3gp,3g2,mj2";
        let c =
            |name, file: Option<&str>, brand| normalize_container(name, file.map(Path::new), brand);
        assert_eq!(c(mov, Some("a.MP4"), Some("isom")), "mp4");
        assert_eq!(c(mov, Some("a.mov"), Some("qt  ")), "mov");
        assert_eq!(c(mov, Some("a.m4v"), None), "mp4");
        assert_eq!(c(mov, Some("a.bin"), Some("qt  ")), "mov");
        assert_eq!(c(mov, None, Some("isom")), "mp4");
        assert_eq!(c("matroska,webm", Some("a.webm"), None), "webm");
        assert_eq!(c("matroska,webm", Some("a.mkv"), None), "mkv");
        assert_eq!(c("matroska,webm", None, None), "mkv");
        assert_eq!(c("avi", Some("a.avi"), None), "avi");
        assert_eq!(c("mpegts", Some("a.ts"), None), "mpegts");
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

    #[test]
    fn info_serializes_with_schema_field_names() {
        let info = parse(HEVC_HDR_MKV, "x.mkv").unwrap();
        let value = serde_json::to_value(&info).unwrap();
        for key in [
            "container",
            "video_codec",
            "audio_codecs",
            "size_bytes",
            "bitrate",
            "width",
            "height",
            "fps",
            "bit_depth",
            "hdr",
            "duration_s",
        ] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
        assert_eq!(value["hdr"], "hdr10");
        assert_eq!(value["subtitle_streams"][1]["kind"], "image");
        let back: ProbeInfo = serde_json::from_value(value).unwrap();
        assert_eq!(back, info);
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
