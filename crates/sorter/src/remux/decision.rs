//! Remux decision (design doc 7.5): pure function over the source probe.

use serde::{Deserialize, Serialize};
use vp_common::generated::{ProbeInfo, SubtitleStreamKind};

/// Video codecs (ffprobe names) that fit into MP4 without re-encoding.
const VIDEO_OK: [&str; 4] = ["h264", "hevc", "av1", "vp9"];
/// Audio codecs that fit into MP4 without re-encoding.
const AUDIO_OK: [&str; 6] = ["aac", "mp3", "ac3", "eac3", "opus", "alac"];
/// Text subtitle codecs that map to `mov_text`.
const SUBTITLE_OK: [&str; 2] = ["subrip", "mov_text"];

/// Options for the lossless remux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemuxSpec {
    /// HEVC needs `-tag:v hvc1` so Apple players accept it.
    pub hvc1: bool,
    /// Text subtitles are converted to `mov_text` (`-c:s mov_text`).
    pub subtitles_to_mov_text: bool,
}

/// Outcome of [`decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemuxDecision {
    /// MP4 container with extension `.mp4`/`.m4v`: place the original directly (extension `.mp4`).
    NotNeeded,
    /// `remux_to_mp4: false`: keep the original container, no warning.
    Disabled,
    /// Everything fits into MP4: remux losslessly.
    Remux(RemuxSpec),
    /// Something would be lost: keep the original container, warning `REMUX_SKIPPED`.
    Keep { reason: String },
}

/// Whether the source already is an MP4 that only needs the library extension.
pub fn is_mp4_source(probe: &ProbeInfo, source_ext: &str) -> bool {
    let is_mp4 = probe.container.split(',').any(|c| c == "mp4");
    is_mp4 && matches!(source_ext, "mp4" | "m4v")
}

/// Decides how a video is put into the library (design doc 7.5).
///
/// Optional probe fields that are missing (`None`) count as unknown and never prevent the remux;
/// the structure check afterwards (or ffmpeg itself) catches what was missed.
pub fn decide(probe: &ProbeInfo, source_ext: &str, remux_to_mp4: bool) -> RemuxDecision {
    if is_mp4_source(probe, source_ext) {
        return RemuxDecision::NotNeeded;
    }
    if !remux_to_mp4 {
        return RemuxDecision::Disabled;
    }

    let mut reasons: Vec<String> = Vec::new();
    let video: &str = &probe.video_codec;
    if !VIDEO_OK.contains(&video) {
        reasons.push(format!("Video {video}"));
    }
    let bad_audio = unique(
        probe
            .audio_streams
            .iter()
            .map(|a| a.codec.as_str())
            .filter(|c| !AUDIO_OK.contains(c)),
    );
    if !bad_audio.is_empty() {
        reasons.push(format!("Audio {}", bad_audio.join(", ")));
    }
    let bad_subs = unique(
        probe
            .subtitle_streams
            .iter()
            .filter(|s| {
                s.kind != SubtitleStreamKind::Text || !SUBTITLE_OK.contains(&s.codec.as_str())
            })
            .map(|s| s.codec.as_str()),
    );
    if !bad_subs.is_empty() {
        reasons.push(format!("Untertitel {}", bad_subs.join(", ")));
    }
    if probe.cover_art == Some(true) {
        reasons.push("Coverbild".to_owned());
    }
    if let Some(n) = probe.extra_video_streams.filter(|n| *n > 0) {
        reasons.push(format!("{n} zusätzliche(r) Videostream(s)"));
    }
    if let Some(n) = probe.attachment_count.filter(|n| *n > 0) {
        reasons.push(format!("{n} Anhang/Anhänge"));
    }
    if !reasons.is_empty() {
        return RemuxDecision::Keep {
            reason: reasons.join("; "),
        };
    }

    RemuxDecision::Remux(RemuxSpec {
        hvc1: video == "hevc",
        subtitles_to_mov_text: probe
            .subtitle_streams
            .iter()
            .any(|s| s.codec.as_str() == "subrip"),
    })
}

/// Distinct values in first-seen order.
fn unique<'a>(items: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// Probe of a Matroska file with H.264/AAC, modified by `f`.
    fn probe(f: impl FnOnce(&mut Value)) -> ProbeInfo {
        let example: Value = serde_json::from_str(include_str!(
            "../../../../schemas/examples/sort.requested.v1.json"
        ))
        .unwrap();
        let mut p = example["data"]["source_probe"].clone();
        p["container"] = "matroska,webm".into();
        p["video_codec"] = "h264".into();
        p["audio_streams"] = json!([{"codec": "aac"}]);
        p["subtitle_streams"] = json!([]);
        for k in ["cover_art", "extra_video_streams", "attachment_count"] {
            p.as_object_mut().unwrap().remove(k);
        }
        f(&mut p);
        serde_json::from_value(p).unwrap()
    }

    fn keep_reason(p: &ProbeInfo) -> String {
        match decide(p, "mkv", true) {
            RemuxDecision::Keep { reason } => reason,
            other => panic!("expected Keep, got {other:?}"),
        }
    }

    #[test]
    fn mp4_sources_need_no_remux_even_when_disabled() {
        let p = probe(|p| p["container"] = "mov,mp4,m4a,3gp,3g2,mj2".into());
        for ext in ["mp4", "m4v"] {
            assert_eq!(decide(&p, ext, true), RemuxDecision::NotNeeded);
            assert_eq!(decide(&p, ext, false), RemuxDecision::NotNeeded);
        }
    }

    #[test]
    fn mov_in_mp4_family_is_remuxed() {
        let p = probe(|p| p["container"] = "mov,mp4,m4a,3gp,3g2,mj2".into());
        assert_eq!(
            decide(&p, "mov", true),
            RemuxDecision::Remux(RemuxSpec {
                hvc1: false,
                subtitles_to_mov_text: false
            })
        );
        assert_eq!(decide(&p, "mov", false), RemuxDecision::Disabled);
    }

    #[test]
    fn disabled_keeps_original_container_without_looking_at_streams() {
        let p = probe(|p| p["video_codec"] = "vc1".into());
        assert_eq!(decide(&p, "mkv", false), RemuxDecision::Disabled);
    }

    #[test]
    fn allowed_video_codecs_remux_and_hevc_gets_hvc1() {
        for (codec, hvc1) in [
            ("h264", false),
            ("hevc", true),
            ("av1", false),
            ("vp9", false),
        ] {
            let p = probe(|p| p["video_codec"] = codec.into());
            assert_eq!(
                decide(&p, "mkv", true),
                RemuxDecision::Remux(RemuxSpec {
                    hvc1,
                    subtitles_to_mov_text: false
                }),
                "{codec}"
            );
        }
    }

    #[test]
    fn every_allowed_audio_codec_remuxes() {
        for codec in ["aac", "mp3", "ac3", "eac3", "opus", "alac"] {
            let p = probe(|p| p["audio_streams"] = json!([{"codec": codec}, {"codec": "aac"}]));
            assert!(
                matches!(decide(&p, "mkv", true), RemuxDecision::Remux(_)),
                "{codec}"
            );
        }
    }

    #[test]
    fn text_subtitles_remux_and_subrip_converts() {
        let p = probe(|p| p["subtitle_streams"] = json!([{"codec": "mov_text", "kind": "text"}]));
        assert_eq!(
            decide(&p, "mkv", true),
            RemuxDecision::Remux(RemuxSpec {
                hvc1: false,
                subtitles_to_mov_text: false
            })
        );
        let p = probe(|p| {
            p["subtitle_streams"] = json!([
                {"codec": "subrip", "kind": "text"},
                {"codec": "mov_text", "kind": "text"}
            ])
        });
        assert_eq!(
            decide(&p, "mkv", true),
            RemuxDecision::Remux(RemuxSpec {
                hvc1: false,
                subtitles_to_mov_text: true
            })
        );
    }

    #[test]
    fn unsupported_codecs_keep_the_container() {
        let p = probe(|p| p["video_codec"] = "vc1".into());
        assert_eq!(keep_reason(&p), "Video vc1");
        let p = probe(|p| p["video_codec"] = "mpeg2video".into());
        assert_eq!(keep_reason(&p), "Video mpeg2video");
        for codec in ["dts", "truehd", "pcm_s16le"] {
            let p = probe(|p| p["audio_streams"] = json!([{"codec": "aac"}, {"codec": codec}]));
            assert_eq!(keep_reason(&p), format!("Audio {codec}"));
        }
    }

    #[test]
    fn ass_and_image_subtitles_keep_the_container() {
        let p = probe(|p| p["subtitle_streams"] = json!([{"codec": "ass", "kind": "text"}]));
        assert_eq!(keep_reason(&p), "Untertitel ass");
        let p = probe(|p| {
            p["subtitle_streams"] = json!([
                {"codec": "hdmv_pgs_subtitle", "kind": "image"},
                {"codec": "dvd_subtitle", "kind": "image"}
            ])
        });
        assert_eq!(
            keep_reason(&p),
            "Untertitel hdmv_pgs_subtitle, dvd_subtitle"
        );
    }

    #[test]
    fn cover_attachments_and_extra_video_keep_the_container() {
        let p = probe(|p| p["cover_art"] = true.into());
        assert_eq!(keep_reason(&p), "Coverbild");
        let p = probe(|p| p["attachment_count"] = 2.into());
        assert_eq!(keep_reason(&p), "2 Anhang/Anhänge");
        let p = probe(|p| p["extra_video_streams"] = 1.into());
        assert_eq!(keep_reason(&p), "1 zusätzliche(r) Videostream(s)");
    }

    #[test]
    fn zero_counts_and_no_cover_do_not_block() {
        let p = probe(|p| {
            p["cover_art"] = false.into();
            p["extra_video_streams"] = 0.into();
            p["attachment_count"] = 0.into();
        });
        assert!(matches!(decide(&p, "mkv", true), RemuxDecision::Remux(_)));
    }

    #[test]
    fn reason_lists_all_findings() {
        let p = probe(|p| {
            p["audio_streams"] = json!([{"codec": "dts"}, {"codec": "dts"}]);
            p["subtitle_streams"] = json!([{"codec": "ass", "kind": "text"}]);
            p["attachment_count"] = 3.into();
        });
        assert_eq!(
            keep_reason(&p),
            "Audio dts; Untertitel ass; 3 Anhang/Anhänge"
        );
    }

    #[test]
    fn missing_optional_fields_are_unknown_and_do_not_block() {
        // `probe()` already drops cover_art, extra_video_streams and attachment_count.
        let p = probe(|_| {});
        assert!(matches!(decide(&p, "mkv", true), RemuxDecision::Remux(_)));
    }
}
