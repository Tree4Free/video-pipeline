//! Profilwahl für den Encoder (Design-Doc 4.4): erste passende Regel aus
//! `analyzer.profile_rules`, sonst das Standardprofil aus der Encoder-Konfiguration.

use vp_common::generated::{AnalyzerConfigProfileRule, AnalyzerConfigProfileRuleWhen};
use vp_common::probe::{HdrFormat, ProbeInfo};

/// Wählt das Profil für ein Video. Die erste Regel, bei der **alle** angegebenen Bedingungen
/// zutreffen, gewinnt (Grenzen inklusive); passt keine, gilt `default_profile`.
pub fn select_profile(
    probe: &ProbeInfo,
    rules: &[AnalyzerConfigProfileRule],
    default_profile: &str,
) -> String {
    rules
        .iter()
        .find(|r| matches(&r.when, probe))
        .map_or_else(|| default_profile.to_owned(), |r| r.profile.to_string())
}

fn matches(when: &AnalyzerConfigProfileRuleWhen, p: &ProbeInfo) -> bool {
    let height = u64::from(p.height);
    let width = u64::from(p.width);
    when.min_height.is_none_or(|v| height >= v.get())
        && when.max_height.is_none_or(|v| height <= v.get())
        && when.min_width.is_none_or(|v| width >= v.get())
        && when.max_width.is_none_or(|v| width <= v.get())
        && when.min_duration_s.is_none_or(|v| p.duration_s >= v)
        && when.max_duration_s.is_none_or(|v| p.duration_s <= v)
        && when.video_codecs.as_ref().is_none_or(|codecs| {
            codecs
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&p.video_codec))
        })
        && when.hdr.is_none_or(|h| h == (p.hdr != HdrFormat::Sdr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe(width: u32, height: u32) -> ProbeInfo {
        ProbeInfo {
            container: "matroska,webm".into(),
            video_codec: "h264".into(),
            width,
            height,
            fps: Some(25.0),
            bit_depth: Some(8),
            hdr: HdrFormat::Sdr,
            duration_s: 120.0,
            size_bytes: 1,
            bitrate: None,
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

    fn rules(v: serde_json::Value) -> Vec<AnalyzerConfigProfileRule> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn no_rules_uses_default() {
        assert_eq!(
            select_profile(&probe(1920, 1080), &[], "standard"),
            "standard"
        );
    }

    #[test]
    fn above_2160p_selects_profile() {
        let r = rules(json!([{ "when": { "min_height": 2161 }, "profile": "uhd" }]));
        assert_eq!(
            select_profile(&probe(3840, 2160), &r, "standard"),
            "standard"
        );
        assert_eq!(select_profile(&probe(7680, 4320), &r, "standard"), "uhd");
        assert_eq!(select_profile(&probe(4096, 2161), &r, "standard"), "uhd");
    }

    #[test]
    fn first_matching_rule_wins() {
        let r = rules(json!([
            { "when": { "min_height": 1000 }, "profile": "first" },
            { "when": { "min_height": 500 }, "profile": "second" }
        ]));
        assert_eq!(select_profile(&probe(1920, 1080), &r, "d"), "first");
        assert_eq!(select_profile(&probe(960, 540), &r, "d"), "second");
        assert_eq!(select_profile(&probe(320, 240), &r, "d"), "d");
    }

    #[test]
    fn bounds_are_inclusive() {
        let r = rules(json!([{
            "when": { "min_width": 100, "max_width": 200, "min_height": 50, "max_height": 60,
                      "min_duration_s": 120.0, "max_duration_s": 120.0 },
            "profile": "p"
        }]));
        assert_eq!(select_profile(&probe(100, 50), &r, "d"), "p");
        assert_eq!(select_profile(&probe(200, 60), &r, "d"), "p");
        assert_eq!(select_profile(&probe(99, 50), &r, "d"), "d");
        assert_eq!(select_profile(&probe(201, 60), &r, "d"), "d");
        assert_eq!(select_profile(&probe(100, 49), &r, "d"), "d");
        assert_eq!(select_profile(&probe(100, 61), &r, "d"), "d");
        let mut short = probe(100, 50);
        short.duration_s = 119.9;
        assert_eq!(select_profile(&short, &r, "d"), "d");
        short.duration_s = 120.1;
        assert_eq!(select_profile(&short, &r, "d"), "d");
    }

    #[test]
    fn all_conditions_must_match() {
        let r = rules(json!([{
            "when": { "min_height": 1000, "video_codecs": ["hevc"] }, "profile": "p"
        }]));
        assert_eq!(select_profile(&probe(1920, 1080), &r, "d"), "d");
        let mut hevc = probe(1920, 1080);
        hevc.video_codec = "hevc".into();
        assert_eq!(select_profile(&hevc, &r, "d"), "p");
    }

    #[test]
    fn codec_and_hdr_conditions() {
        let r = rules(json!([
            { "when": { "hdr": true }, "profile": "hdr" },
            { "when": { "video_codecs": ["av1", "vp9"] }, "profile": "modern" }
        ]));
        let mut p = probe(1920, 1080);
        assert_eq!(select_profile(&p, &r, "d"), "d");
        p.video_codec = "vp9".into();
        assert_eq!(select_profile(&p, &r, "d"), "modern");
        p.hdr = HdrFormat::Hlg;
        assert_eq!(select_profile(&p, &r, "d"), "hdr");
        let sdr_rule = rules(json!([{ "when": { "hdr": false }, "profile": "sdr" }]));
        p.hdr = HdrFormat::Sdr;
        assert_eq!(select_profile(&p, &sdr_rule, "d"), "sdr");
        p.hdr = HdrFormat::Hdr10;
        assert_eq!(select_profile(&p, &sdr_rule, "d"), "d");
    }
}
