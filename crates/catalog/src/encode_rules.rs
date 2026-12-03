//! The encode rules (`analyzer.encode_policy`, design doc 6.8) as a SQL predicate over the
//! catalog's video table.
//!
//! The analyzer decides with `vp_analyzer::encode_policy::evaluate` on the probe of one stored
//! file. The catalog has to count, sum and page over the whole library, so it re-implements the
//! same rules as a [`VideoFilter`]. Keep both in sync (the tests below mirror the analyzer's
//! cases with the same numbers):
//!
//! | Rule | Predicate |
//! |---|---|
//! | `mode: off` | no match at all (`None`) |
//! | `min_size_mb` | MiB, saturating; `size >= min` (inclusive); `0` = no condition |
//! | `skip_codecs` | ASCII case-insensitive; an unknown codec is not skipped; empty = no condition |
//! | `min_bits_per_pixel` | `bpp >= min` (inclusive); unknown bpp never matches unless the minimum is 0 |
//!
//! Known deviation: the analyzer evaluates the probe of the *stored* file (after remuxing); the
//! catalog has no video bit rate for it and uses the `src_*` columns. The video stream is copied
//! losslessly, so values differ only by container overhead of the total bit rate (< 1 %).
//! Only videos in the library that have not been encoded yet (`encode_status` `NONE`) match.

use serde_json::{Value, json};
use vp_common::generated::{EncodePolicyConfig, EncodePolicyConfigMode};

use crate::db::videos::{EncodeStatus, VideoFilter};

const MIB: u64 = 1024 * 1024;

/// The conditions of an enabled policy.
struct Rules {
    min_size_bytes: Option<i64>,
    exclude_codecs: Vec<String>,
    min_bits_per_pixel: Option<f64>,
}

fn rules(policy: &EncodePolicyConfig) -> Option<Rules> {
    if policy.mode == EncodePolicyConfigMode::Off {
        return None;
    }
    let min_bytes = policy.min_size_mb.saturating_mul(MIB);
    Some(Rules {
        min_size_bytes: (min_bytes > 0).then(|| i64::try_from(min_bytes).unwrap_or(i64::MAX)),
        exclude_codecs: policy
            .skip_codecs
            .iter()
            .map(|c| c.to_ascii_lowercase())
            .collect(),
        min_bits_per_pixel: (policy.min_bits_per_pixel > 0.0).then_some(policy.min_bits_per_pixel),
    })
}

/// Videos that the rules would encode now; `None` if the policy never selects (`mode: off`).
pub fn rule_filter(policy: &EncodePolicyConfig) -> Option<VideoFilter> {
    let r = rules(policy)?;
    Some(VideoFilter {
        library_only: true,
        encode_statuses: vec![EncodeStatus::NotEncoded],
        min_size_bytes: r.min_size_bytes,
        exclude_codecs: r.exclude_codecs,
        min_bits_per_pixel: r.min_bits_per_pixel,
        ..VideoFilter::default()
    })
}

/// The same selection as an `EncodeSelectionFilter` object (query parameters of
/// `GET /videos`), so the UI can list the matches and hand exactly this set to
/// `POST /videos/encode`.
pub fn rule_query(policy: &EncodePolicyConfig) -> Option<Value> {
    let r = rules(policy)?;
    let mut m = serde_json::Map::new();
    m.insert(
        "encode_status".into(),
        json!([EncodeStatus::NotEncoded.as_str()]),
    );
    if let Some(n) = r.min_size_bytes {
        m.insert("min_size_bytes".into(), json!(n));
    }
    if !r.exclude_codecs.is_empty() {
        m.insert("exclude_codec".into(), json!(r.exclude_codecs));
    }
    if let Some(b) = r.min_bits_per_pixel {
        m.insert("min_bits_per_pixel".into(), json!(b));
    }
    Some(Value::Object(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::db::videos::{self, MediaInfo, NewVideo, VideoStatus};
    use rusqlite::Connection;

    const GIB2: i64 = 2048 * MIB as i64;

    fn policy(v: Value) -> EncodePolicyConfig {
        serde_json::from_value(v).unwrap()
    }

    /// 1920x1080 @ 25 fps, 10_368_000 bit/s = 0.2 bits/pixel, 2 GiB, h264 (analyzer fixture).
    fn media() -> MediaInfo {
        MediaInfo {
            video_codec: Some("h264".into()),
            size_bytes: Some(GIB2),
            width: Some(1920),
            height: Some(1080),
            fps: Some(25.0),
            video_bitrate: Some(10_368_000),
            ..MediaInfo::default()
        }
    }

    fn add(conn: &Connection, n: u32, status: VideoStatus, src: &MediaInfo) -> i64 {
        let id = videos::insert(
            conn,
            &NewVideo {
                correlation_id: format!("c{n}"),
                original_name: format!("v{n}.mkv"),
                origin: "manual".into(),
                origin_ref: None,
                status,
                sha256_original: format!("sha{n}"),
                created_at: "2026-01-01T00:00:00.000Z".into(),
            },
        )
        .unwrap();
        videos::set_source_info(conn, id, src, None, Some(120.0), "2026-01-01T00:00:00.000Z")
            .unwrap();
        id
    }

    /// Whether a library video with this source would be selected by the policy.
    fn selected(p: &EncodePolicyConfig, src: &MediaInfo) -> bool {
        let conn = testutil::conn();
        add(&conn, 1, VideoStatus::Stored, src);
        match rule_filter(p) {
            Some(f) => videos::count_and_size(&conn, &f).unwrap().0 == 1,
            None => false,
        }
    }

    #[test]
    fn defaults_select_large_inefficient_file() {
        assert!(selected(&EncodePolicyConfig::default(), &media()));
    }

    #[test]
    fn mode_off_selects_nothing() {
        let p = policy(json!({ "mode": "off" }));
        assert!(rule_filter(&p).is_none());
        assert!(rule_query(&p).is_none());
        assert!(!selected(&p, &media()));
    }

    #[test]
    fn size_boundary_is_inclusive_in_mib() {
        let p = policy(json!({ "min_size_mb": 1024 }));
        let mut m = media();
        m.size_bytes = Some(1024 * MIB as i64);
        assert!(selected(&p, &m));
        m.size_bytes = Some(1024 * MIB as i64 - 1);
        assert!(!selected(&p, &m));
    }

    #[test]
    fn min_size_zero_accepts_any_size() {
        let p = policy(json!({ "min_size_mb": 0 }));
        let mut m = media();
        m.size_bytes = Some(0);
        assert!(selected(&p, &m));
        m.size_bytes = None;
        assert!(selected(&p, &m));
    }

    #[test]
    fn huge_min_size_saturates() {
        let p = policy(json!({ "min_size_mb": u64::MAX }));
        assert_eq!(rule_filter(&p).unwrap().min_size_bytes, Some(i64::MAX));
        assert!(!selected(&p, &media()));
    }

    #[test]
    fn skipped_codec_is_case_insensitive() {
        let p = policy(json!({ "skip_codecs": ["av1", "hevc"] }));
        let mut m = media();
        for codec in ["HEVC", "hevc", "av1", "AV1"] {
            m.video_codec = Some(codec.into());
            assert!(!selected(&p, &m), "{codec}");
        }
        m.video_codec = Some("vp9".into());
        assert!(selected(&p, &m));
        // An unknown codec is not in `skip_codecs`.
        m.video_codec = None;
        assert!(selected(&p, &m));
    }

    #[test]
    fn empty_skip_codecs_selects_av1() {
        let p = policy(json!({ "skip_codecs": [] }));
        let mut m = media();
        m.video_codec = Some("av1".into());
        assert!(selected(&p, &m));
    }

    #[test]
    fn bits_per_pixel_threshold_is_inclusive() {
        let p = policy(json!({ "min_bits_per_pixel": 0.2 }));
        let mut m = media();
        assert!(selected(&p, &m), "exactly the threshold");
        m.video_bitrate = Some(5_184_000); // 0.1 bits/pixel
        assert!(!selected(&p, &m));
    }

    #[test]
    fn unknown_bits_per_pixel_is_no_match() {
        let p = EncodePolicyConfig::default();
        let mut m = media();
        m.video_bitrate = None;
        assert!(!selected(&p, &m), "bit rate missing");
        let mut m = media();
        m.fps = None;
        assert!(!selected(&p, &m), "fps missing");
        let mut m = media();
        m.fps = Some(0.0);
        assert!(!selected(&p, &m), "fps 0");
        let mut m = media();
        m.width = Some(0);
        assert!(!selected(&p, &m), "width 0");
    }

    #[test]
    fn unknown_bits_per_pixel_matches_when_threshold_is_zero() {
        let p = policy(json!({ "min_bits_per_pixel": 0 }));
        let mut m = media();
        m.video_bitrate = None;
        m.fps = None;
        assert!(selected(&p, &m));
    }

    #[test]
    fn only_library_videos_not_yet_encoded_match() {
        let conn = testutil::conn();
        let p = EncodePolicyConfig::default();
        let m = media();
        add(&conn, 1, VideoStatus::Stored, &m);
        add(&conn, 2, VideoStatus::Unorganized, &m);
        add(&conn, 3, VideoStatus::SortQueued, &m);
        let done = add(&conn, 4, VideoStatus::Stored, &m);
        videos::set_encode_status(&conn, done, EncodeStatus::Done, None, "t", None).unwrap();
        let skipped = add(&conn, 5, VideoStatus::Stored, &m);
        videos::set_encode_status(&conn, skipped, EncodeStatus::Skipped, None, "t", None).unwrap();
        let (count, size) = videos::count_and_size(&conn, &rule_filter(&p).unwrap()).unwrap();
        assert_eq!((count, size), (2, 2 * GIB2));
    }

    #[test]
    fn query_describes_the_same_selection() {
        let p = policy(json!({
            "min_size_mb": 10, "min_bits_per_pixel": 0.1, "skip_codecs": ["av1", "hevc"]
        }));
        let q = rule_query(&p).unwrap();
        assert_eq!(
            q,
            json!({
                "encode_status": ["NONE"],
                "min_size_bytes": 10 * MIB,
                "exclude_codec": ["av1", "hevc"],
                "min_bits_per_pixel": 0.1,
            })
        );
        // Without conditions only the encode status remains.
        let p = policy(json!({ "min_size_mb": 0, "min_bits_per_pixel": 0, "skip_codecs": [] }));
        assert_eq!(
            rule_query(&p).unwrap(),
            json!({ "encode_status": ["NONE"] })
        );
    }
}
