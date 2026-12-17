//! `ffprobe` wrapper and the technical metadata model.
//!
//! `ffprobe` runs as an external process
//! (`ffprobe -v error -print_format json -show_format -show_streams <file>`).
//! The call sits behind [`ProbeRunner`] so tests run without `ffprobe`; parsing
//! ([`parse_probe_output`]) is a pure function.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Errors while probing a file.
///
/// Mapping to reject reasons: [`ProbeError::NoVideoStream`] → `NO_VIDEO_STREAM`,
/// everything else → `PROBE_FAILED`.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// `ffprobe` could not be started (not installed, no permission, ...).
    #[error("failed to start {binary}: {source}")]
    Spawn {
        binary: String,
        #[source]
        source: std::io::Error,
    },
    /// `ffprobe` did not answer within the time limit.
    #[error("ffprobe timed out after {0:?}")]
    Timeout(Duration),
    /// `ffprobe` exited with an error (e.g. a broken file).
    #[error("ffprobe failed (exit code {exit_code:?}): {stderr}")]
    ProcessFailed {
        exit_code: Option<i32>,
        stderr: String,
    },
    /// The output was not JSON in the expected format.
    #[error("ffprobe returned invalid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    /// The file has no video stream (cover images do not count).
    #[error("no video stream found")]
    NoVideoStream,
    /// A required field is missing in the ffprobe output or invalid
    /// (e.g. width 0, no duration).
    #[error("ffprobe output lacks required field `{0}`")]
    MissingField(&'static str),
}

/// Raw output of an `ffprobe` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProbeOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Runs `ffprobe` for a file. Replaced by a fake in tests.
pub trait ProbeRunner: Send + Sync {
    fn run(&self, path: &Path) -> impl Future<Output = Result<RawProbeOutput, ProbeError>> + Send;
}

/// Runs the real `ffprobe` as a child process.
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
    /// `ffprobe` from `PATH`, time limit 60 s.
    pub fn new() -> Self {
        Self::default()
    }

    /// Uses another `ffprobe` binary.
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    /// Sets the time limit (`None` = no limit).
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

/// Determines [`ProbeInfo`] for files through a [`ProbeRunner`].
#[derive(Debug, Clone, Default)]
pub struct Prober<R = FfprobeRunner> {
    runner: R,
}

impl<R: ProbeRunner> Prober<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }

    /// Probes a file. `path` is a physical path, not a logical one.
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

/// Evaluates the output of an `ffprobe` run.
pub fn parse_probe_output(raw: &RawProbeOutput) -> Result<ProbeInfo, ProbeError> {
    if !raw.success {
        return Err(ProbeError::ProcessFailed {
            exit_code: raw.exit_code,
            stderr: raw.stderr.clone(),
        });
    }
    parse_probe_json(&raw.stdout)
}

/// Parses the JSON of `ffprobe -print_format json -show_format -show_streams`.
pub fn parse_probe_json(json: &[u8]) -> Result<ProbeInfo, ProbeError> {
    let raw: ffprobe_json::Output = serde_json::from_slice(json)?;
    ProbeInfo::from_ffprobe(raw)
}

/// HDR format of a video stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrFormat {
    /// No HDR.
    Sdr,
    /// PQ (SMPTE ST 2084) with static metadata.
    Hdr10,
    /// PQ with dynamic metadata (SMPTE ST 2094-40).
    #[serde(rename = "hdr10plus")]
    Hdr10Plus,
    /// Hybrid Log-Gamma (ARIB STD-B67).
    Hlg,
    /// Dolby Vision (configuration record present).
    DolbyVision,
}

/// Kind of subtitle track: text can be converted to `mov_text` (MP4), images cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleKind {
    Text,
    Image,
}

/// Audio track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioStream {
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    /// Bit/s, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u64>,
    /// Hz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Language tag; `und` is left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Subtitle track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleStream {
    pub codec: String,
    pub kind: SubtitleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Technical metadata of a video file.
///
/// The first video stream that is not a cover image counts as the main video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeInfo {
    /// Raw ffprobe `format_name`, e.g. `matroska,webm`.
    pub container: String,
    pub video_codec: String,
    pub width: u32,
    pub height: u32,
    /// Frame rate (`avg_frame_rate`, else `r_frame_rate`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Bits per color component, derived from `pix_fmt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    pub hdr: HdrFormat,
    pub duration_s: f64,
    pub size_bytes: u64,
    /// Total bit rate in bit/s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u64>,
    pub audio_streams: Vec<AudioStream>,
    pub subtitle_streams: Vec<SubtitleStream>,
    /// At least one video stream is a cover image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<bool>,
    /// Non-cover video streams besides the main video.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_video_streams: Option<u64>,
    /// Attachment streams (e.g. fonts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_count: Option<u64>,
}

impl ProbeInfo {
    /// Best audio stream: most channels, then highest bitrate (unknown counts as 0).
    ///
    /// On a tie the last stream wins (`Iterator::max_by_key` semantics). Used by the
    /// quality comparison.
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

    /// Codecs of all audio tracks in file order.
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
        })
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// Raw structure of the ffprobe JSON output (only the fields used).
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
        /// Cover image or thumbnails instead of real video.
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

/// Matroska `DURATION` tag `"00:00:02.001000000"` → 2.001.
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

/// Bits per color component from the ffmpeg pixel format, e.g. `yuv420p10le` → 10.
fn bit_depth_from_pix_fmt(pix_fmt: &str) -> Option<u8> {
    let name = pix_fmt.trim().to_ascii_lowercase();
    let name = name
        .strip_suffix("le")
        .or_else(|| name.strip_suffix("be"))
        .unwrap_or(&name);

    // Semi-planar formats: p010/p012/p016, p210, p410 ..., nv12/nv16/nv21/nv24 (8 bit).
    if let Some(rest) = name.strip_prefix('p') {
        if rest.len() == 3 && rest.bytes().all(|b| b.is_ascii_digit()) {
            return rest[1..].parse().ok();
        }
    }
    if name.starts_with("nv") {
        return Some(8);
    }
    // Packed RGB formats state bits per pixel.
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
    // Planar formats: yuv420p10, yuva444p12, gbrp16, gray10 ...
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

/// Unknown codecs count as image subtitles because they cannot be converted to
/// `mov_text` reliably.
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
    const AV1_MP4: &str = include_str!("../tests/fixtures/probe/av1_mp4.json");
    const VP9_WEBM: &str = include_str!("../tests/fixtures/probe/vp9_webm.json");
    const AUDIO_ONLY: &str = include_str!("../tests/fixtures/probe/audio_only_m4a.json");
    const BROKEN_STDOUT: &str = include_str!("../tests/fixtures/probe/broken_mp4.stdout.json");
    const BROKEN_STDERR: &str = include_str!("../tests/fixtures/probe/broken_mp4.stderr.txt");

    fn parse(json: &str) -> Result<ProbeInfo, ProbeError> {
        parse_probe_json(json.as_bytes())
    }

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("value present");
        assert!((actual - expected).abs() < 1e-3, "{actual} != {expected}");
    }

    struct FakeRunner(RawProbeOutput);

    impl ProbeRunner for FakeRunner {
        async fn run(&self, _path: &Path) -> Result<RawProbeOutput, ProbeError> {
            Ok(self.0.clone())
        }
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
    }

    #[test]
    fn hevc_10bit_hdr_mkv() {
        let info = parse(HEVC_HDR_MKV).unwrap();
        assert_eq!(info.video_codec, "hevc");
        assert_eq!(info.bit_depth, Some(10));
        assert_eq!(info.hdr, HdrFormat::Hdr10);
        assert_close(Some(info.duration_s), 2.001);
        assert_eq!(info.audio_streams[0].channels, Some(6));
    }

    #[test]
    fn av1_and_vp9() {
        let av1 = parse(AV1_MP4).unwrap();
        assert_eq!(av1.video_codec, "av1");
        assert_eq!((av1.width, av1.height), (1280, 720));
        let vp9 = parse(VP9_WEBM).unwrap();
        assert_eq!(vp9.video_codec, "vp9");
        assert!(vp9.subtitle_streams.is_empty());
    }

    #[test]
    fn audio_only_is_no_video() {
        assert!(matches!(parse(AUDIO_ONLY), Err(ProbeError::NoVideoStream)));
    }

    #[test]
    fn invalid_json_is_an_error() {
        assert!(matches!(parse("{"), Err(ProbeError::InvalidJson(_))));
    }

    #[test]
    fn video_bit_rate_and_best_audio() {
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
        assert_eq!(p.best_audio_stream().unwrap().channels, Some(6));
        assert_eq!(p.video_bit_rate(), Some(4_488_000));
        p.audio_streams = vec![audio(Some(2), Some(5_000_000))];
        assert_eq!(p.video_bit_rate(), None);
    }

    #[tokio::test]
    async fn broken_file_is_process_failure() {
        let prober = Prober::new(FakeRunner(RawProbeOutput {
            success: false,
            exit_code: Some(1),
            stdout: BROKEN_STDOUT.as_bytes().to_vec(),
            stderr: BROKEN_STDERR.trim().to_owned(),
        }));
        match prober.probe(Path::new("/x.mp4")).await {
            Err(ProbeError::ProcessFailed { exit_code, stderr }) => {
                assert_eq!(exit_code, Some(1));
                assert!(stderr.contains("moov atom not found"), "{stderr}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn pixel_formats() {
        for (fmt, bits) in [
            ("yuv420p", 8),
            ("yuv420p10le", 10),
            ("p010le", 10),
            ("nv12", 8),
            ("gbrp12le", 12),
            ("rgb48be", 16),
        ] {
            assert_eq!(bit_depth_from_pix_fmt(fmt), Some(bits), "{fmt}");
        }
    }
}
