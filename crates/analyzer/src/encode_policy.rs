//! Encode rules (`analyzer.encode_policy`, design doc 6.8): decides from the probe of the stored
//! file whether a video is encoded automatically after it has been sorted into the library.
//!
//! A pure function: no I/O, no clock. All rules must be met for [`PolicyVerdict::Encode`].

use std::fmt;

use vp_common::generated::{EncodePolicyConfig, EncodePolicyConfigMode};
use vp_common::probe::ProbeInfo;

/// Outcome of the rule evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum PolicyVerdict {
    /// All rules are met; the video gets encoded.
    Encode,
    /// At least one rule is not met.
    Skip(SkipReason),
}

/// Why a video is not encoded automatically (first rule that failed).
#[derive(Debug, Clone, PartialEq)]
pub enum SkipReason {
    /// `mode: off`: only manual selection.
    ModeOff,
    /// The file is smaller than `min_size_mb`.
    TooSmall { size_bytes: u64, min_bytes: u64 },
    /// The video codec is listed in `skip_codecs`.
    CodecSkipped(String),
    /// Bits per pixel below `min_bits_per_pixel`: already efficient.
    AlreadyEfficient { bits_per_pixel: f64, min: f64 },
    /// Bit rate or frame rate unknown; unknown does not meet the rule.
    BitsPerPixelUnknown,
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModeOff => write!(f, "encode_policy.mode is off"),
            Self::TooSmall {
                size_bytes,
                min_bytes,
            } => write!(f, "file too small ({size_bytes} < {min_bytes} bytes)"),
            Self::CodecSkipped(codec) => write!(f, "codec {codec} is in skip_codecs"),
            Self::AlreadyEfficient {
                bits_per_pixel,
                min,
            } => write!(
                f,
                "already efficient ({bits_per_pixel:.4} < {min} bits/pixel)"
            ),
            Self::BitsPerPixelUnknown => {
                write!(f, "bits per pixel unknown (bit rate or frame rate missing)")
            }
        }
    }
}

/// Evaluates the encode rules against the probe of the stored file.
///
/// Order: `mode`, size (`min_size_mb` is MiB, boundary inclusive: exactly the minimum is
/// encoded), codec (case-insensitive), bits per pixel (boundary inclusive). An unknown
/// bits-per-pixel value does not meet the rule unless `min_bits_per_pixel` is 0.
pub fn evaluate(policy: &EncodePolicyConfig, probe: &ProbeInfo) -> PolicyVerdict {
    if policy.mode == EncodePolicyConfigMode::Off {
        return PolicyVerdict::Skip(SkipReason::ModeOff);
    }
    let min_bytes = policy.min_size_mb.saturating_mul(1024 * 1024);
    if probe.size_bytes < min_bytes {
        return PolicyVerdict::Skip(SkipReason::TooSmall {
            size_bytes: probe.size_bytes,
            min_bytes,
        });
    }
    if policy
        .skip_codecs
        .iter()
        .any(|c| c.eq_ignore_ascii_case(&probe.video_codec))
    {
        return PolicyVerdict::Skip(SkipReason::CodecSkipped(probe.video_codec.clone()));
    }
    let min = policy.min_bits_per_pixel;
    match probe.bits_per_pixel() {
        Some(bpp) if bpp < min => PolicyVerdict::Skip(SkipReason::AlreadyEfficient {
            bits_per_pixel: bpp,
            min,
        }),
        Some(_) => PolicyVerdict::Encode,
        None if min > 0.0 => PolicyVerdict::Skip(SkipReason::BitsPerPixelUnknown),
        None => PolicyVerdict::Encode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vp_common::probe::HdrFormat;

    const MIB: u64 = 1024 * 1024;

    fn policy(v: serde_json::Value) -> EncodePolicyConfig {
        serde_json::from_value(v).unwrap()
    }

    /// 1920x1080 @ 25 fps, 10_368_000 bit/s = 0.2 bits/pixel, 2 GiB, h264.
    fn probe() -> ProbeInfo {
        ProbeInfo {
            container: "matroska,webm".into(),
            video_codec: "h264".into(),
            width: 1920,
            height: 1080,
            fps: Some(25.0),
            bit_depth: Some(8),
            hdr: HdrFormat::Sdr,
            duration_s: 120.0,
            size_bytes: 2048 * MIB,
            bitrate: Some(10_368_000),
            audio_streams: vec![],
            subtitle_streams: vec![],
            cover_art: None,
            extra_video_streams: None,
            attachment_count: None,
            color: None,
            mastering_display: None,
            content_light: None,
            vfr: None,
        }
    }

    #[test]
    fn defaults_encode_large_inefficient_file() {
        assert_eq!(
            evaluate(&EncodePolicyConfig::default(), &probe()),
            PolicyVerdict::Encode
        );
    }

    #[test]
    fn mode_off_never_encodes() {
        let p = policy(json!({ "mode": "off" }));
        assert_eq!(
            evaluate(&p, &probe()),
            PolicyVerdict::Skip(SkipReason::ModeOff)
        );
    }

    #[test]
    fn size_boundary_is_inclusive_in_mib() {
        let p = policy(json!({ "min_size_mb": 1024 }));
        let mut pr = probe();
        pr.size_bytes = 1024 * MIB;
        assert_eq!(evaluate(&p, &pr), PolicyVerdict::Encode);
        pr.size_bytes = 1024 * MIB - 1;
        assert_eq!(
            evaluate(&p, &pr),
            PolicyVerdict::Skip(SkipReason::TooSmall {
                size_bytes: 1024 * MIB - 1,
                min_bytes: 1024 * MIB
            })
        );
    }

    #[test]
    fn min_size_zero_accepts_any_size() {
        let p = policy(json!({ "min_size_mb": 0 }));
        let mut pr = probe();
        pr.size_bytes = 0;
        assert_eq!(evaluate(&p, &pr), PolicyVerdict::Encode);
    }

    #[test]
    fn skipped_codec_is_case_insensitive() {
        let p = policy(json!({ "skip_codecs": ["av1", "hevc"] }));
        let mut pr = probe();
        pr.video_codec = "HEVC".into();
        assert_eq!(
            evaluate(&p, &pr),
            PolicyVerdict::Skip(SkipReason::CodecSkipped("HEVC".into()))
        );
        pr.video_codec = "av1".into();
        assert!(matches!(
            evaluate(&p, &pr),
            PolicyVerdict::Skip(SkipReason::CodecSkipped(_))
        ));
        pr.video_codec = "vp9".into();
        assert_eq!(evaluate(&p, &pr), PolicyVerdict::Encode);
    }

    #[test]
    fn empty_skip_codecs_encodes_av1() {
        let p = policy(json!({ "skip_codecs": [] }));
        let mut pr = probe();
        pr.video_codec = "av1".into();
        assert_eq!(evaluate(&p, &pr), PolicyVerdict::Encode);
    }

    #[test]
    fn bits_per_pixel_threshold() {
        let p = policy(json!({ "min_bits_per_pixel": 0.2 }));
        let mut pr = probe();
        // Exactly the threshold meets the rule.
        assert_eq!(evaluate(&p, &pr), PolicyVerdict::Encode);
        pr.bitrate = Some(5_184_000); // 0.1 bits/pixel
        match evaluate(&p, &pr) {
            PolicyVerdict::Skip(SkipReason::AlreadyEfficient {
                bits_per_pixel,
                min,
            }) => {
                assert!((bits_per_pixel - 0.1).abs() < 1e-9);
                assert!((min - 0.2).abs() < 1e-9);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn unknown_bits_per_pixel_does_not_meet_the_rule() {
        let p = EncodePolicyConfig::default();
        let mut pr = probe();
        pr.bitrate = None;
        assert_eq!(
            evaluate(&p, &pr),
            PolicyVerdict::Skip(SkipReason::BitsPerPixelUnknown)
        );
        let mut pr = probe();
        pr.fps = None;
        assert_eq!(
            evaluate(&p, &pr),
            PolicyVerdict::Skip(SkipReason::BitsPerPixelUnknown)
        );
    }

    #[test]
    fn unknown_bits_per_pixel_passes_when_threshold_is_zero() {
        let p = policy(json!({ "min_bits_per_pixel": 0 }));
        let mut pr = probe();
        pr.bitrate = None;
        pr.fps = None;
        assert_eq!(evaluate(&p, &pr), PolicyVerdict::Encode);
    }

    #[test]
    fn rules_are_checked_in_order() {
        // Too small and av1: size comes first.
        let p = EncodePolicyConfig::default();
        let mut pr = probe();
        pr.size_bytes = 1;
        pr.video_codec = "av1".into();
        assert!(matches!(
            evaluate(&p, &pr),
            PolicyVerdict::Skip(SkipReason::TooSmall { .. })
        ));
        assert!(!SkipReason::BitsPerPixelUnknown.to_string().is_empty());
    }
}
