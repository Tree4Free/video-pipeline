//! Duplikate: `GET /duplicates` und `GET /duplicates/{duplicate_id}` (lesend).
//! `POST /duplicates/recheck` steht in [`super::recheck`].

use std::collections::HashMap;
use std::str::FromStr;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value, json};
use vp_common::generated::{
    QualityComparison, QualityComparisonCriteriaItemResult as Outcome,
    QualityComparisonCriterion as Criterion,
};

use super::AppState;
use super::error::ApiError;
use super::model::video_summary;
use super::paging::{ApiPage, PageParams, api_page};
use super::query::QueryParams;
use super::videos::{artist_ref, probe_info};
use crate::db::duplicates::{self, Duplicate, DuplicateFilter, DuplicateStatus};
use crate::db::frames::{self, VpdqFrame};
use crate::db::videos::{MediaInfo, StuckPolicy, Video, is_stalled};
use crate::db::{DbError, Page, sort_info, videos};

/// Höchstzahl Stellen in `matched_segments`.
const MAX_SEGMENTS: usize = 12;
/// Standardtoleranz (Hamming), wenn `thresholds.distance_tolerance` fehlt.
const DEFAULT_TOLERANCE: u32 = 31;
/// Höchstzahl der Frames des neuen Videos, die verglichen werden.
const MAX_QUERY_FRAMES: usize = 512;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/duplicates", get(list))
        .route("/duplicates/recheck", post(super::recheck::recheck))
        .route("/duplicates/{duplicate_id}", get(get_duplicate))
}

fn parse_filter(q: &QueryParams) -> Result<DuplicateFilter, ApiError> {
    let mut statuses = Vec::new();
    for s in q.all("status") {
        statuses.push(
            DuplicateStatus::from_str(s)
                .map_err(|_| ApiError::bad_request(format!("invalid `status` {s:?}")))?,
        );
    }
    if statuses.is_empty() {
        statuses.push(DuplicateStatus::Open);
    }
    let match_type = match q.get("match_type") {
        None => None,
        Some(m @ ("exact" | "perceptual" | "partial")) => Some(m.to_owned()),
        Some(_) => {
            return Err(ApiError::bad_request(
                "`match_type` must be one of exact, perceptual, partial",
            ));
        }
    };
    Ok(DuplicateFilter {
        statuses,
        match_type,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Segment {
    pub new_t_s: f64,
    pub existing_t_s: f64,
    pub distance: u32,
}

fn hamming(a: &[u8; 32], b: &[u8; 32]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Je Frame des neuen Videos der nächste Frame des Bestands (Hamming-Distanz). Treffer
/// bis `max_distance` bleiben; daraus höchstens `limit` zeitlich gleichmäßig verteilte Paare.
pub fn matched_segments(
    new: &[VpdqFrame],
    existing: &[VpdqFrame],
    max_distance: u32,
    limit: usize,
) -> Vec<Segment> {
    if limit == 0 || new.is_empty() || existing.is_empty() {
        return Vec::new();
    }
    let step = new.len().div_ceil(MAX_QUERY_FRAMES).max(1);
    let mut hits: Vec<Segment> = new
        .iter()
        .step_by(step)
        .filter_map(|n| {
            let (best, dist) = existing
                .iter()
                .map(|e| (e, hamming(&n.pdq_hash, &e.pdq_hash)))
                .min_by_key(|(_, d)| *d)?;
            (dist <= max_distance).then(|| Segment {
                new_t_s: n.timestamp_s.max(0.0),
                existing_t_s: best.timestamp_s.max(0.0),
                distance: dist,
            })
        })
        .collect();
    hits.sort_by(|a, b| a.new_t_s.total_cmp(&b.new_t_s));
    if hits.len() <= limit {
        return hits;
    }
    if limit == 1 {
        return vec![hits.swap_remove(0)];
    }
    let last = hits.len() - 1;
    (0..limit)
        .map(|i| hits[i * last / (limit - 1)].clone())
        .collect()
}

struct Ctx<'a> {
    conn: &'a Connection,
    now: DateTime<Utc>,
    policy: &'a StuckPolicy,
    artists: HashMap<i64, Option<(i64, String)>>,
}

impl Ctx<'_> {
    fn video(&mut self, id: i64) -> Result<(Video, Value), DbError> {
        let v = videos::get(self.conn, id)?.ok_or_else(|| DbError::InvalidValue {
            column: "duplicates.video_id",
            value: id.to_string(),
        })?;
        let sort = sort_info::get(self.conn, id)?;
        let artist = artist_ref(
            self.conn,
            &mut self.artists,
            sort.as_ref().and_then(|s| s.artist_id),
        )?;
        let stalled = is_stalled(self.conn, &v, self.now, self.policy)?;
        let json = video_summary(
            &v,
            Some(stalled),
            sort.as_ref().map(|s| s.title.as_str()),
            artist.as_ref(),
        );
        Ok((v, json))
    }

    /// `DuplicateSummary` samt der beiden Videos.
    fn summary(&mut self, d: &Duplicate) -> Result<(Map<String, Value>, Video, Video), DbError> {
        let (new_v, new_json) = self.video(d.video_id)?;
        let (existing_v, existing_json) = self.video(d.existing_id)?;
        let detected =
            duplicates::detected_at(self.conn, d)?.unwrap_or_else(|| new_v.created_at.clone());
        let Value::Object(m) = json!({
            "id": d.id,
            "status": d.status.as_str(),
            "match_type": d.match_type,
            "query_match_pct": d.query_match_pct,
            "target_match_pct": d.target_match_pct,
            "new_is_better": d.new_is_better,
            "new_video": new_json,
            "existing_video": existing_json,
            "detected_at": detected,
            "resolved_by": d.resolved_by,
            "resolved_at": d.resolved_at,
        }) else {
            unreachable!("object literal")
        };
        Ok((m, new_v, existing_v))
    }
}

async fn list(
    State(state): State<AppState>,
    q: QueryParams,
) -> Result<Json<ApiPage<Value>>, ApiError> {
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let filter = parse_filter(&q)?;
    let policy = state.stuck_policy.get();
    let found = state
        .readers
        .read(move |conn| {
            let found = duplicates::list(conn, &filter, page)?;
            let mut ctx = Ctx {
                conn,
                now: Utc::now(),
                policy: &policy,
                artists: HashMap::new(),
            };
            let mut items = Vec::with_capacity(found.items.len());
            for d in &found.items {
                items.push(Value::Object(ctx.summary(d)?.0));
            }
            Ok(Page {
                items,
                total: found.total,
                limit: found.limit,
                offset: found.offset,
            })
        })
        .await?;
    Ok(Json(api_page(found, Ok)?))
}

fn json_text(raw: Option<&str>) -> Option<Value> {
    raw.and_then(|r| serde_json::from_str(r).ok())
}

/// True for an object already in the API shape (`criteria[].name` + `winner`), e.g. legacy rows.
fn is_api_shaped(v: &Value) -> bool {
    v.get("new_is_better").is_some_and(Value::is_boolean)
        && v.get("criteria")
            .and_then(Value::as_array)
            .is_some_and(|c| {
                c.iter()
                    .all(|i| i.get("name").is_some() && i.get("winner").is_some())
            })
}

/// Maps the stored comparison (event schema `QualityComparison`) to the OpenAPI shape.
/// Malformed input yields `Value::Null` instead of an error.
fn api_comparison(raw: Option<&str>, new_src: &MediaInfo, existing_src: &MediaInfo) -> Value {
    let Some(v) = json_text(raw) else {
        return Value::Null;
    };
    if is_api_shaped(&v) {
        return v;
    }
    let Ok(stored) = serde_json::from_value::<QualityComparison>(v) else {
        return Value::Null;
    };
    let dims = |m: &MediaInfo| match (m.width, m.height) {
        (Some(w), Some(h)) => Some(json!({"width": w, "height": h})),
        _ => None,
    };
    let criteria: Vec<Value> = stored
        .criteria
        .iter()
        .map(|c| {
            let name = match c.criterion {
                Criterion::Resolution => "resolution",
                Criterion::Duration => "duration",
                Criterion::ColorDepth => "bit_depth_hdr",
                Criterion::EffectiveQuality => "effective_quality",
                Criterion::Audio => "audio",
            };
            let winner = match c.result {
                Outcome::NewBetter => "new",
                Outcome::ExistingBetter => "existing",
                Outcome::Equal => "equal",
            };
            let (new_value, existing_value) = if c.criterion == Criterion::Resolution {
                (
                    dims(new_src).unwrap_or_else(|| json!(c.new_value)),
                    dims(existing_src).unwrap_or_else(|| json!(c.existing_value)),
                )
            } else {
                (json!(c.new_value), json!(c.existing_value))
            };
            let mut m = json!({
                "name": name,
                "new_value": new_value,
                "existing_value": existing_value,
                "winner": winner,
            });
            if let Some(w) = c.weight {
                m["weight"] = json!(w);
            }
            m
        })
        .collect();
    json!({"new_is_better": stored.new_is_better, "criteria": criteria})
}

async fn get_duplicate(
    State(state): State<AppState>,
    Path(duplicate_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = duplicate_id
        .parse::<i64>()
        .ok()
        .filter(|id| *id >= 1)
        .ok_or_else(|| ApiError::bad_request("invalid duplicate id"))?;
    let policy = state.stuck_policy.get();
    let found = state
        .readers
        .read(move |conn| {
            let Some(d) = duplicates::get(conn, id)? else {
                return Ok(None);
            };
            let mut ctx = Ctx {
                conn,
                now: Utc::now(),
                policy: &policy,
                artists: HashMap::new(),
            };
            let (mut m, new_v, existing_v) = ctx.summary(&d)?;
            let thresholds = match json_text(d.thresholds.as_deref()) {
                Some(v @ Value::Object(_)) => v,
                _ => json!({}),
            };
            let tolerance = thresholds
                .get("distance_tolerance")
                .and_then(Value::as_u64)
                .and_then(|t| u32::try_from(t).ok())
                .unwrap_or(DEFAULT_TOLERANCE);
            let segments = matched_segments(
                &frames::for_video(conn, d.video_id)?,
                &frames::for_video(conn, d.existing_id)?,
                tolerance,
                MAX_SEGMENTS,
            );
            let comparison =
                api_comparison(d.comparison.as_deref(), &new_v.source, &existing_v.source);
            if comparison.is_null() && d.comparison.is_some() {
                tracing::warn!(
                    duplicate_id = d.id,
                    "stored comparison is malformed, omitting"
                );
            }
            m.insert(
                "new_source".into(),
                probe_info(&new_v.source, new_v.src_hdr.as_deref(), new_v.duration_s),
            );
            m.insert(
                "existing_source".into(),
                probe_info(
                    &existing_v.source,
                    existing_v.src_hdr.as_deref(),
                    existing_v.duration_s,
                ),
            );
            m.insert("comparison".into(), comparison);
            m.insert("thresholds".into(), thresholds);
            m.insert("matched_segments".into(), json!(segments));
            Ok(Some(Value::Object(m)))
        })
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(found))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored() -> String {
        json!({"new_is_better": true, "decisive_criterion": "resolution", "criteria": [
            {"criterion": "resolution", "new_value": 2073600.0, "existing_value": 921600.0, "result": "new_better", "weight": 16.0},
            {"criterion": "duration", "new_value": 60.0, "existing_value": 61.0, "result": "existing_better"},
            {"criterion": "color_depth", "new_value": 8.0, "existing_value": 8.0, "result": "equal"},
            {"criterion": "effective_quality", "new_value": 1.0, "existing_value": 1.0, "result": "equal"},
            {"criterion": "audio", "new_value": 2.0, "existing_value": 2.0, "result": "equal"}
        ]})
        .to_string()
    }

    fn dims(w: Option<i64>, h: Option<i64>) -> MediaInfo {
        MediaInfo {
            width: w,
            height: h,
            ..Default::default()
        }
    }

    #[test]
    fn api_comparison_maps_names_winners_and_resolution() {
        let v = api_comparison(
            Some(&stored()),
            &dims(Some(1920), Some(1080)),
            &dims(Some(1280), Some(720)),
        );
        assert_eq!(v["new_is_better"], true);
        assert!(v.get("decisive_criterion").is_none());
        let c = v["criteria"].as_array().unwrap();
        let names: Vec<_> = c.iter().map(|i| i["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "resolution",
                "duration",
                "bit_depth_hdr",
                "effective_quality",
                "audio"
            ]
        );
        assert_eq!(c[0]["winner"], "new");
        assert_eq!(c[1]["winner"], "existing");
        assert_eq!(c[2]["winner"], "equal");
        assert_eq!(c[0]["weight"], 16.0);
        assert_eq!(c[0]["new_value"], json!({"width": 1920, "height": 1080}));
        assert_eq!(
            c[0]["existing_value"],
            json!({"width": 1280, "height": 720})
        );
    }

    #[test]
    fn api_comparison_resolution_falls_back_to_pixels() {
        let v = api_comparison(Some(&stored()), &dims(Some(1920), None), &dims(None, None));
        assert_eq!(v["criteria"][0]["new_value"], 2073600.0);
        assert_eq!(v["criteria"][0]["existing_value"], 921600.0);
    }

    #[test]
    fn api_comparison_passes_legacy_and_nulls_garbage() {
        let m = dims(None, None);
        let legacy = json!({"new_is_better": false, "criteria": [
            {"name": "audio", "new_value": 1, "existing_value": 2, "winner": "existing"}]});
        assert_eq!(api_comparison(Some(&legacy.to_string()), &m, &m), legacy);
        for bad in [None, Some("not json"), Some(r#"{"foo":1}"#), Some("[]")] {
            assert!(api_comparison(bad, &m, &m).is_null(), "{bad:?}");
        }
    }

    fn frame(n: i64, t: f64, seed: u8) -> VpdqFrame {
        let mut h = [0u8; 32];
        // Jeder Frame hat ein eigenes Bitmuster (weit auseinander).
        h[(seed as usize) % 32] = 0xFF;
        h[(seed as usize / 32) % 32] ^= 0x0F;
        h[31 - (seed as usize % 16)] ^= seed;
        VpdqFrame {
            frame_number: n,
            timestamp_s: t,
            quality: 100,
            pdq_hash: h,
        }
    }

    fn series(offset: f64, count: u8) -> Vec<VpdqFrame> {
        (0..count)
            .map(|i| {
                frame(
                    i64::from(i),
                    f64::from(i) + offset,
                    i.wrapping_mul(7).wrapping_add(3),
                )
            })
            .collect()
    }

    #[test]
    fn matched_segments_finds_shifted_pairs() {
        let new = series(5.0, 4);
        let existing = series(0.0, 4);
        let s = matched_segments(&new, &existing, 31, 12);
        assert_eq!(s.len(), 4);
        for (i, seg) in s.iter().enumerate() {
            assert_eq!(seg.new_t_s, i as f64 + 5.0);
            assert_eq!(seg.existing_t_s, i as f64);
            assert_eq!(seg.distance, 0);
        }
    }

    #[test]
    fn matched_segments_limit_12() {
        let new = series(0.0, 40);
        let s = matched_segments(&new, &new, 31, 12);
        assert_eq!(s.len(), 12);
        assert_eq!(s[0].new_t_s, 0.0);
        assert_eq!(s[11].new_t_s, 39.0);
        assert!(s.windows(2).all(|w| w[0].new_t_s < w[1].new_t_s));
    }

    #[test]
    fn matched_segments_respects_tolerance() {
        let mut new = series(0.0, 1);
        let existing = series(0.0, 1);
        new[0].pdq_hash[0] ^= 0b0000_0111; // Distanz 3
        assert_eq!(matched_segments(&new, &existing, 3, 12).len(), 1);
        assert_eq!(matched_segments(&new, &existing, 2, 12).len(), 0);
    }

    #[test]
    fn matched_segments_empty_without_frames() {
        let f = series(0.0, 3);
        assert!(matched_segments(&[], &f, 31, 12).is_empty());
        assert!(matched_segments(&f, &[], 31, 12).is_empty());
    }
}
