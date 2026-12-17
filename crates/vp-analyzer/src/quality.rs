//! Quality comparison of a duplicate with the existing video.
//!
//! Every enabled criterion yields +1 (the new video is better), -1 (worse) or 0 (equal or
//! unknown). The sum of sign × weight decides: the new video is better if it is above 0. If
//! every weight is larger than the sum of all smaller ones (default 16/8/4/2/1), this is a
//! strict comparison in descending weight order.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use vp_core::probe::{HdrFormat, ProbeInfo};

/// Two durations are equal within this many seconds.
pub const DURATION_TOLERANCE_S: f64 = 2.0;
/// Relative tolerance within which the effective quality counts as equal.
pub const EFFECTIVE_QUALITY_TOLERANCE: f64 = 0.1;
/// Relative tolerance within which audio bit rates count as equal.
pub const AUDIO_BITRATE_TOLERANCE: f64 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Criterion {
    /// More pixels.
    Resolution,
    /// Longer (beyond the tolerance).
    Duration,
    /// HDR before SDR, then more bits per component.
    ColorDepthHdr,
    /// Video bit rate per pixel and frame, weighted by codec efficiency.
    EffectiveQuality,
    /// More channels, then higher bit rate of the best audio track.
    Audio,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CriterionConfig {
    pub criterion: Criterion,
    pub weight: f64,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn enabled() -> bool {
    true
}

/// Settings of the comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityConfig {
    pub criteria: Vec<CriterionConfig>,
    /// Efficiency factor per codec (ffprobe name); unknown codecs count as 1.0.
    pub codec_efficiency: BTreeMap<String, f64>,
}

impl Default for QualityConfig {
    fn default() -> Self {
        Self {
            criteria: [
                (Criterion::Resolution, 16.0),
                (Criterion::Duration, 8.0),
                (Criterion::ColorDepthHdr, 4.0),
                (Criterion::EffectiveQuality, 2.0),
                (Criterion::Audio, 1.0),
            ]
            .into_iter()
            .map(|(criterion, weight)| CriterionConfig {
                criterion,
                weight,
                enabled: true,
            })
            .collect(),
            codec_efficiency: [
                ("mpeg2video", 0.5),
                ("mpeg4", 0.7),
                ("h264", 1.0),
                ("vp9", 1.4),
                ("hevc", 1.5),
                ("av1", 1.8),
            ]
            .into_iter()
            .map(|(c, f)| (c.to_owned(), f))
            .collect(),
        }
    }
}

impl QualityConfig {
    fn efficiency(&self, codec: &str) -> f64 {
        self.codec_efficiency
            .get(&codec.to_ascii_lowercase())
            .copied()
            .filter(|f| f.is_finite() && *f > 0.0)
            .unwrap_or(1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    NewBetter,
    ExistingBetter,
    Equal,
    Unknown,
}

impl Verdict {
    fn sign(self) -> f64 {
        match self {
            Verdict::NewBetter => 1.0,
            Verdict::ExistingBetter => -1.0,
            Verdict::Equal | Verdict::Unknown => 0.0,
        }
    }
}

/// Result of one criterion, with the compared values for display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CriterionResult {
    pub criterion: Criterion,
    pub weight: f64,
    pub verdict: Verdict,
    pub new: String,
    pub existing: String,
}

/// Result of [`compare`]; stored as JSON in `duplicates.comparison`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub new_is_better: bool,
    pub score: f64,
    pub criteria: Vec<CriterionResult>,
}

/// Compares the new video with the existing one.
pub fn compare(new: &ProbeInfo, existing: &ProbeInfo, config: &QualityConfig) -> Comparison {
    let criteria: Vec<CriterionResult> = config
        .criteria
        .iter()
        .filter(|c| c.enabled)
        .map(|c| evaluate(c, new, existing, config))
        .collect();
    let score = criteria.iter().map(|r| r.verdict.sign() * r.weight).sum();
    Comparison {
        new_is_better: score > 0.0,
        score,
        criteria,
    }
}

fn evaluate(
    c: &CriterionConfig,
    new: &ProbeInfo,
    existing: &ProbeInfo,
    config: &QualityConfig,
) -> CriterionResult {
    let (verdict, n, e) = match c.criterion {
        Criterion::Resolution => {
            let (n, e) = (pixels(new), pixels(existing));
            (
                ord(n, e),
                format!("{}x{}", new.width, new.height),
                format!("{}x{}", existing.width, existing.height),
            )
        }
        Criterion::Duration => {
            let d = |p: &ProbeInfo| Some(p.duration_s).filter(|d| d.is_finite() && *d >= 0.0);
            (
                abs(d(new), d(existing), DURATION_TOLERANCE_S),
                format!("{:.1} s", new.duration_s),
                format!("{:.1} s", existing.duration_s),
            )
        }
        Criterion::ColorDepthHdr => {
            let hdr = |p: &ProbeInfo| Some(p.hdr != HdrFormat::Sdr);
            let verdict = match ord(hdr(new), hdr(existing)) {
                Verdict::Equal => ord(new.bit_depth, existing.bit_depth),
                v => v,
            };
            let show = |p: &ProbeInfo| {
                format!(
                    "{:?}, {} bit",
                    p.hdr,
                    p.bit_depth.map_or("?".to_owned(), |b| b.to_string())
                )
            };
            (verdict, show(new), show(existing))
        }
        Criterion::EffectiveQuality => {
            let q = |p: &ProbeInfo| {
                p.bits_per_pixel()
                    .map(|b| b * config.efficiency(&p.video_codec))
            };
            let show = |p: &ProbeInfo| match q(p) {
                Some(v) => format!("{v:.4} ({})", p.video_codec),
                None => format!("? ({})", p.video_codec),
            };
            (
                rel(q(new), q(existing), EFFECTIVE_QUALITY_TOLERANCE),
                show(new),
                show(existing),
            )
        }
        Criterion::Audio => {
            let best = |p: &ProbeInfo| p.best_audio_stream().cloned();
            let (bn, be) = (best(new), best(existing));
            let ch = |a: &Option<vp_core::probe::AudioStream>| a.as_ref().and_then(|a| a.channels);
            let br = |a: &Option<vp_core::probe::AudioStream>| {
                a.as_ref().and_then(|a| a.bitrate).map(|b| b as f64)
            };
            let verdict = match ord(ch(&bn), ch(&be)) {
                Verdict::Equal | Verdict::Unknown => rel(br(&bn), br(&be), AUDIO_BITRATE_TOLERANCE),
                v => v,
            };
            let show = |a: &Option<vp_core::probe::AudioStream>| match a {
                Some(a) => format!(
                    "{} ch, {} kbit/s",
                    a.channels.map_or("?".to_owned(), |c| c.to_string()),
                    a.bitrate.map_or("?".to_owned(), |b| (b / 1000).to_string())
                ),
                None => "none".to_owned(),
            };
            (verdict, show(&bn), show(&be))
        }
    };
    CriterionResult {
        criterion: c.criterion,
        weight: c.weight,
        verdict,
        new: n,
        existing: e,
    }
}

fn pixels(p: &ProbeInfo) -> Option<u64> {
    (p.width > 0 && p.height > 0).then(|| u64::from(p.width) * u64::from(p.height))
}

fn ord<T: Ord>(new: Option<T>, existing: Option<T>) -> Verdict {
    match (new, existing) {
        (Some(n), Some(e)) => match n.cmp(&e) {
            std::cmp::Ordering::Greater => Verdict::NewBetter,
            std::cmp::Ordering::Less => Verdict::ExistingBetter,
            std::cmp::Ordering::Equal => Verdict::Equal,
        },
        _ => Verdict::Unknown,
    }
}

fn abs(new: Option<f64>, existing: Option<f64>, tolerance: f64) -> Verdict {
    match (new, existing) {
        (Some(n), Some(e)) if n > e + tolerance => Verdict::NewBetter,
        (Some(n), Some(e)) if e > n + tolerance => Verdict::ExistingBetter,
        (Some(_), Some(_)) => Verdict::Equal,
        _ => Verdict::Unknown,
    }
}

fn rel(new: Option<f64>, existing: Option<f64>, tolerance: f64) -> Verdict {
    match (new, existing) {
        (Some(n), Some(e)) if n > e * (1.0 + tolerance) => Verdict::NewBetter,
        (Some(n), Some(e)) if e > n * (1.0 + tolerance) => Verdict::ExistingBetter,
        (Some(_), Some(_)) => Verdict::Equal,
        _ => Verdict::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(w: u32, h: u32, duration: f64, codec: &str, bitrate: u64) -> ProbeInfo {
        serde_json::from_value(serde_json::json!({
            "container": "mov,mp4",
            "video_codec": codec,
            "width": w,
            "height": h,
            "fps": 25.0,
            "bit_depth": 8,
            "hdr": "sdr",
            "duration_s": duration,
            "size_bytes": 1,
            "bitrate": bitrate,
            "audio_streams": [{"codec": "aac", "channels": 2, "bitrate": 128000}],
            "subtitle_streams": []
        }))
        .unwrap()
    }

    #[test]
    fn higher_resolution_wins_over_everything_else() {
        let cfg = QualityConfig::default();
        let big = probe(1920, 1080, 100.0, "h264", 2_000_000);
        let small = probe(1280, 720, 200.0, "hevc", 9_000_000);
        let c = compare(&big, &small, &cfg);
        assert!(c.new_is_better, "{c:?}");
        assert!(!compare(&small, &big, &cfg).new_is_better);
    }

    #[test]
    fn efficiency_decides_between_equal_resolutions() {
        let cfg = QualityConfig::default();
        let h264 = probe(1920, 1080, 100.0, "h264", 4_000_000);
        let hevc = probe(1920, 1080, 100.0, "hevc", 4_000_000);
        let c = compare(&hevc, &h264, &cfg);
        assert!(c.new_is_better);
        let eq = c
            .criteria
            .iter()
            .find(|r| r.criterion == Criterion::EffectiveQuality)
            .unwrap();
        assert_eq!(eq.verdict, Verdict::NewBetter);
        // Identical files are not better.
        assert!(!compare(&h264, &h264, &cfg).new_is_better);
    }
}
