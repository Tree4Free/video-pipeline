//! Duplikate: `GET /duplicates`, `GET /duplicates/{duplicate_id}` (lesend) und der Vertrag von
//! `POST /duplicates/recheck` (Stub, `501` bis #166).

use std::collections::HashMap;
use std::str::FromStr;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::AppState;
use super::actions::body;
use super::error::ApiError;
use super::model::video_summary;
use super::paging::{ApiPage, PageParams, api_page};
use super::query::QueryParams;
use super::videos::{artist_ref, probe_info};
use crate::db::duplicates::{self, Duplicate, DuplicateFilter, DuplicateStatus};
use crate::db::frames::{self, VpdqFrame};
use crate::db::videos::{StuckPolicy, Video, is_stalled};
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
        .route("/duplicates/recheck", post(recheck))
        .route("/duplicates/{duplicate_id}", get(get_duplicate))
}

/// Schwellwerte für „Erneut prüfen“ (Design-Doc 5.5); fehlend = aktuelle Konfiguration.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecheckThresholds {
    distance_tolerance: Option<u32>,
    quality_tolerance: Option<u32>,
    match_percent_duplicate: Option<f64>,
    match_percent_partial: Option<f64>,
    candidate_min_hits: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecheckRequest {
    thresholds: Option<RecheckThresholds>,
    duplicate_ids: Option<Vec<i64>>,
}

impl RecheckRequest {
    /// Grenzen wie im OpenAPI-Vertrag (`RecheckRequest`).
    fn validate(&self) -> Result<(), ApiError> {
        if let Some(t) = &self.thresholds {
            if t.distance_tolerance.is_some_and(|v| v > 256) {
                return Err(ApiError::bad_request(
                    "`distance_tolerance` must be 0..=256",
                ));
            }
            if t.quality_tolerance.is_some_and(|v| v > 100) {
                return Err(ApiError::bad_request("`quality_tolerance` must be 0..=100"));
            }
            for (name, v) in [
                ("match_percent_duplicate", t.match_percent_duplicate),
                ("match_percent_partial", t.match_percent_partial),
            ] {
                if v.is_some_and(|v| !(0.0..=100.0).contains(&v)) {
                    return Err(ApiError::bad_request(format!("`{name}` must be 0..=100")));
                }
            }
            if t.candidate_min_hits.is_some_and(|v| v < 1) {
                return Err(ApiError::bad_request("`candidate_min_hits` must be >= 1"));
            }
        }
        if let Some(ids) = &self.duplicate_ids {
            if ids.is_empty() || ids.len() > 100 {
                return Err(ApiError::bad_request(
                    "`duplicate_ids` must hold 1..=100 ids",
                ));
            }
            if ids.iter().any(|id| *id < 1) {
                return Err(ApiError::bad_request("`duplicate_ids` must be >= 1"));
            }
            let mut sorted = ids.clone();
            sorted.sort_unstable();
            sorted.dedup();
            if sorted.len() != ids.len() {
                return Err(ApiError::bad_request("`duplicate_ids` must be unique"));
            }
        }
        Ok(())
    }
}

/// `POST /duplicates/recheck`: Vertrag steht, Umsetzung folgt in #166 (Query `vp.matcher.recheck`).
async fn recheck(b: Bytes) -> Result<Json<Value>, ApiError> {
    let req: RecheckRequest = body(&b)?;
    req.validate()?;
    Err(ApiError::NotImplemented(
        "recheck: the matcher query `vp.matcher.recheck` is not wired yet (#166)".into(),
    ))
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
    let policy = state.stuck_policy.clone();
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

async fn get_duplicate(
    State(state): State<AppState>,
    Path(duplicate_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = duplicate_id
        .parse::<i64>()
        .ok()
        .filter(|id| *id >= 1)
        .ok_or_else(|| ApiError::bad_request("invalid duplicate id"))?;
    let policy = state.stuck_policy.clone();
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
            let comparison = match json_text(d.comparison.as_deref()) {
                Some(v @ Value::Object(_)) => v,
                _ => Value::Null,
            };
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
