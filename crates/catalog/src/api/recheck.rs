//! `POST /duplicates/recheck`: „Erneut prüfen“ (Design-Doc 5.5).
//!
//! Der Catalog bestimmt die Videos der betroffenen Paare, fragt den Matcher per Query
//! `vp.matcher.recheck` (ändert den Index nicht) und vergleicht die neuen Kandidaten mit den
//! gespeicherten Paaren: unverändert / geändert / entfällt / neu.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use vp_common::generated::{
    MatchCandidate, MatcherRecheckRequestV1, MatcherRecheckRequestV1Thresholds,
    MatcherRecheckResponseV1, Percent,
};
use vp_common::nats::query::{QueryClient, QueryError};

use super::AppState;
use super::actions::body;
use super::commands::BoxFuture;
use super::error::ApiError;
use crate::db::duplicates::{self, Duplicate};
use crate::db::videos;

/// Höchstzahl verschiedener neuer Videos je Anfrage (wie `maxItems` der Matcher-Query).
const MAX_VIDEOS: usize = 100;
/// Zwei Prozentwerte gelten bis zu dieser Abweichung als gleich.
const PCT_EPSILON: f64 = 0.05;
/// Timeout der Matcher-Query. Die Bereichssuche für bis zu 100 Videos hält den Matcher-Lock
/// mehrere Sekunden; der Wert liegt deutlich über der Standardabfrage (5 s).
pub const RECHECK_TIMEOUT: Duration = Duration::from_secs(15);
/// Wiederholungsempfehlung bei `503`.
const RETRY_AFTER_S: u64 = 5;

/// Schickt die Matcher-Query; dyn-fähig, weil [`QueryClient`] generisch und damit nicht dyn ist.
pub trait RecheckClient: Send + Sync {
    fn recheck(
        &self,
        req: MatcherRecheckRequestV1,
    ) -> BoxFuture<'_, Result<MatcherRecheckResponseV1, QueryError>>;
}

/// Adapter für jeden [`QueryClient`]: produktiv `NatsQueryClient`, in Tests `MockQueryClient`.
pub struct QueryRecheck<C>(pub C);

impl<C: QueryClient> RecheckClient for QueryRecheck<C> {
    fn recheck(
        &self,
        req: MatcherRecheckRequestV1,
    ) -> BoxFuture<'_, Result<MatcherRecheckResponseV1, QueryError>> {
        Box::pin(async move { self.0.request(&req).await })
    }
}

/// Ohne NATS-Verbindung: immer „kein Responder“ (`503`).
pub struct NoNats;

impl RecheckClient for NoNats {
    fn recheck(
        &self,
        _req: MatcherRecheckRequestV1,
    ) -> BoxFuture<'_, Result<MatcherRecheckResponseV1, QueryError>> {
        Box::pin(async {
            Err(QueryError::NoResponders {
                subject: "vp.matcher.recheck".into(),
            })
        })
    }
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

    /// Überschreibungen für die Matcher-Query; Prozentwerte sind bereits auf 0..=100 geprüft.
    fn query_thresholds(&self) -> Option<MatcherRecheckRequestV1Thresholds> {
        let t = self.thresholds.as_ref()?;
        Some(MatcherRecheckRequestV1Thresholds {
            candidate_min_hits: t
                .candidate_min_hits
                .and_then(|v| std::num::NonZeroU64::new(u64::from(v))),
            distance_tolerance: t.distance_tolerance.map(i64::from),
            match_percent_duplicate: t.match_percent_duplicate.map(Percent::from),
            match_percent_partial: t.match_percent_partial.map(Percent::from),
            quality_tolerance: t.quality_tolerance.map(i64::from),
        })
    }

    /// Wirksame Schwellwerte ohne Matcher-Antwort (keine Paare): Überschreibungen über den
    /// Schema-Standardwerten. Die laufende Konfiguration kennt der Catalog nicht.
    fn default_effective(&self) -> Value {
        let t = self.thresholds.as_ref();
        serde_json::json!({
            "distance_tolerance": t.and_then(|t| t.distance_tolerance).unwrap_or(31),
            "quality_tolerance": t.and_then(|t| t.quality_tolerance).unwrap_or(50),
            "match_percent_duplicate": t.and_then(|t| t.match_percent_duplicate).unwrap_or(80.0),
            "match_percent_partial": t.and_then(|t| t.match_percent_partial).unwrap_or(80.0),
            "candidate_min_hits": t.and_then(|t| t.candidate_min_hits).unwrap_or(8),
        })
    }
}

/// Ein gespeichertes Paar mit ULIDs statt interner IDs.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredPair {
    pub duplicate_id: i64,
    /// Neue Datei des Falls.
    pub video: String,
    /// Bestandsvideo des Falls.
    pub existing: String,
    pub match_type: String,
    pub query_match_pct: f64,
    pub target_match_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecheckMatch {
    pub match_type: String,
    pub query_match_pct: f64,
    pub target_match_pct: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Unchanged,
    Changed,
    Dropped,
    Added,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecheckPair {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_id: Option<i64>,
    pub video_id: String,
    pub other_video_id: String,
    pub change: Change,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<RecheckMatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<RecheckMatch>,
}

fn after(c: &MatchCandidate) -> RecheckMatch {
    RecheckMatch {
        match_type: c.match_type.to_string(),
        query_match_pct: c.query_match_pct.0,
        target_match_pct: c.target_match_pct.0,
    }
}

/// Vergleicht für das Video `video` die gespeicherten Paare mit den neuen Kandidaten.
///
/// * `stored`: gespeicherte Paare der Auswahl, die `video` betreffen. Ein umgekehrt gespeichertes
///   Paar (`video` ist dort das Bestandsvideo) wird erkannt; seine Prozentwerte werden
///   getauscht, damit sie aus Sicht von `video` stehen.
/// * `known_others`: Videos, mit denen `video` in einem nicht ausgewählten Fall steht (z. B.
///   bereits entschieden). Ein Kandidat daraus ist nicht „neu“.
///
/// Ergebnis: nach `duplicate_id` aufsteigend, `added` am Ende (nach Kandidaten-Reihenfolge).
pub fn diff_pairs(
    video: &str,
    stored: &[StoredPair],
    known_others: &HashSet<String>,
    candidates: &[MatchCandidate],
) -> Vec<RecheckPair> {
    let found: HashMap<&str, &MatchCandidate> = candidates
        .iter()
        .map(|c| (c.video_id.0.as_str(), c))
        .collect();
    let mut stored: Vec<&StoredPair> = stored.iter().collect();
    stored.sort_by_key(|p| p.duplicate_id);
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for p in stored {
        let (other, q, t) = if p.video == video {
            (p.existing.as_str(), p.query_match_pct, p.target_match_pct)
        } else {
            (p.video.as_str(), p.target_match_pct, p.query_match_pct)
        };
        seen.insert(other);
        let before = RecheckMatch {
            match_type: p.match_type.clone(),
            query_match_pct: q,
            target_match_pct: t,
        };
        let (change, after) = match found.get(other) {
            None => (Change::Dropped, None),
            Some(c) => {
                let now = after(c);
                let same = now.match_type == before.match_type
                    && (now.query_match_pct - q).abs() <= PCT_EPSILON
                    && (now.target_match_pct - t).abs() <= PCT_EPSILON;
                (
                    if same {
                        Change::Unchanged
                    } else {
                        Change::Changed
                    },
                    Some(now),
                )
            }
        };
        out.push(RecheckPair {
            duplicate_id: Some(p.duplicate_id),
            video_id: video.to_owned(),
            other_video_id: other.to_owned(),
            change,
            before: Some(before),
            after,
        });
    }
    for c in candidates {
        let other = c.video_id.0.as_str();
        if seen.contains(other) || known_others.contains(other) {
            continue;
        }
        seen.insert(other);
        out.push(RecheckPair {
            duplicate_id: None,
            video_id: video.to_owned(),
            other_video_id: other.to_owned(),
            change: Change::Added,
            before: None,
            after: Some(after(c)),
        });
    }
    out
}

fn map_query_error(e: QueryError) -> ApiError {
    match e {
        QueryError::Timeout { .. } => {
            ApiError::GatewayTimeout("the matcher did not answer in time".into())
        }
        QueryError::NoResponders { .. } | QueryError::Nats(_) => ApiError::Unavailable {
            retry_after_s: RETRY_AFTER_S,
        },
        QueryError::Service {
            code: 400, message, ..
        } => ApiError::BadRequest(message),
        other => ApiError::Internal(other.to_string()),
    }
}

/// Ausgewählte Paare und Kontext für den Vergleich.
struct Selection {
    /// Neue Videos (ULIDs) in Reihenfolge des ersten Auftretens.
    videos: Vec<String>,
    stored: Vec<StoredPair>,
    /// Je Video: Gegenstellen aus nicht ausgewählten Fällen.
    known: HashMap<String, HashSet<String>>,
    truncated: bool,
}

enum Selected {
    Found(Selection),
    UnknownDuplicate(i64),
}

fn ulid_of(conn: &rusqlite::Connection, id: i64) -> Result<String, crate::db::DbError> {
    videos::get(conn, id)?
        .map(|v| v.correlation_id)
        .ok_or_else(|| crate::db::DbError::InvalidValue {
            column: "duplicates.video_id",
            value: id.to_string(),
        })
}

fn select(
    conn: &rusqlite::Connection,
    duplicate_ids: Option<&[i64]>,
) -> Result<Selected, crate::db::DbError> {
    let mut chosen: Vec<Duplicate> = Vec::new();
    let mut truncated = false;
    match duplicate_ids {
        Some(ids) => {
            for id in ids {
                match duplicates::get(conn, *id)? {
                    Some(d) => chosen.push(d),
                    None => return Ok(Selected::UnknownDuplicate(*id)),
                }
            }
            let distinct: HashSet<i64> = chosen.iter().map(|d| d.video_id).collect();
            if distinct.len() > MAX_VIDEOS {
                // Der Vertrag erlaubt höchstens 100 IDs, also nie erreichbar; zur Sicherheit.
                truncated = true;
            }
        }
        None => {
            let mut picked: HashSet<i64> = HashSet::new();
            for d in duplicates::list_open(conn)? {
                if picked.contains(&d.video_id) {
                    chosen.push(d);
                } else if picked.len() < MAX_VIDEOS {
                    picked.insert(d.video_id);
                    chosen.push(d);
                } else {
                    truncated = true;
                }
            }
        }
    }
    let mut ulids: HashMap<i64, String> = HashMap::new();
    let mut order: Vec<i64> = Vec::new();
    let mut stored = Vec::with_capacity(chosen.len());
    for d in &chosen {
        for id in [d.video_id, d.existing_id] {
            if let Entry::Vacant(e) = ulids.entry(id) {
                e.insert(ulid_of(conn, id)?);
            }
        }
        if !order.contains(&d.video_id) {
            order.push(d.video_id);
        }
        stored.push(StoredPair {
            duplicate_id: d.id,
            video: ulids[&d.video_id].clone(),
            existing: ulids[&d.existing_id].clone(),
            match_type: d.match_type.clone(),
            query_match_pct: d.query_match_pct.unwrap_or(0.0),
            target_match_pct: d.target_match_pct.unwrap_or(0.0),
        });
    }
    // Gegenstellen aus nicht ausgewählten Fällen (entschieden, rückwärts gespeichert, …).
    let chosen_ids: HashSet<i64> = chosen.iter().map(|d| d.id).collect();
    let mut known: HashMap<String, HashSet<String>> = HashMap::new();
    for video in &order {
        let me = ulids[video].clone();
        for d in duplicates::for_video(conn, *video)? {
            if chosen_ids.contains(&d.id) && d.video_id == *video {
                continue;
            }
            let other = if d.video_id == *video {
                d.existing_id
            } else {
                d.video_id
            };
            if let Entry::Vacant(e) = ulids.entry(other) {
                e.insert(ulid_of(conn, other)?);
            }
            known
                .entry(me.clone())
                .or_default()
                .insert(ulids[&other].clone());
        }
    }
    Ok(Selected::Found(Selection {
        videos: order.iter().map(|v| ulids[v].clone()).collect(),
        stored,
        known,
        truncated,
    }))
}

/// `POST /duplicates/recheck`.
pub async fn recheck(
    State(state): State<AppState>,
    b: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let req: RecheckRequest = body(&b)?;
    req.validate()?;
    let ids = req.duplicate_ids.clone();
    let selection = match state
        .readers
        .read(move |conn| select(conn, ids.as_deref()))
        .await?
    {
        Selected::UnknownDuplicate(id) => {
            return Err(ApiError::NotFoundDetail(format!("no duplicate case {id}")));
        }
        Selected::Found(s) => s,
    };
    if selection.videos.is_empty() {
        return Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "thresholds": req.default_effective(),
                "pairs": [],
                "truncated": false,
            })),
        ));
    }
    let query = MatcherRecheckRequestV1 {
        sample_size: None,
        thresholds: req.query_thresholds(),
        video_ids: selection
            .videos
            .iter()
            .map(|v| v.parse())
            .collect::<Result<_, _>>()
            .map_err(|_| ApiError::Internal("stored video id is not a ULID".into()))?,
    };
    let resp = state
        .recheck
        .recheck(query)
        .await
        .map_err(map_query_error)?;

    let candidates: HashMap<&str, &[MatchCandidate]> = resp
        .results
        .iter()
        .map(|r| (r.video_id.0.as_str(), r.candidates.as_slice()))
        .collect();
    let no_known = HashSet::new();
    let mut pairs = Vec::new();
    for video in &selection.videos {
        let stored: Vec<StoredPair> = selection
            .stored
            .iter()
            .filter(|p| &p.video == video)
            .cloned()
            .collect();
        // Videos in `missing` haben keine Kandidaten: ihre Paare entfallen.
        let cands = candidates.get(video.as_str()).copied().unwrap_or(&[]);
        let known = selection.known.get(video).unwrap_or(&no_known);
        pairs.extend(diff_pairs(video, &stored, known, cands));
    }
    let thresholds =
        serde_json::to_value(&resp.thresholds).map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "thresholds": thresholds,
            "pairs": pairs,
            "truncated": selection.truncated,
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    const B: &str = "01J9QH2B4C6D8E0F1G3H5J7K9M";
    const C: &str = "01JD80A2B4C6D8E0F1G3H5J7K9";

    fn stored(id: i64, video: &str, existing: &str, ty: &str, q: f64, t: f64) -> StoredPair {
        StoredPair {
            duplicate_id: id,
            video: video.into(),
            existing: existing.into(),
            match_type: ty.into(),
            query_match_pct: q,
            target_match_pct: t,
        }
    }

    fn cand(video: &str, ty: &str, q: f64, t: f64) -> MatchCandidate {
        serde_json::from_value(serde_json::json!({
            "video_id": video, "match_type": ty, "query_match_pct": q, "target_match_pct": t
        }))
        .unwrap()
    }

    fn none() -> HashSet<String> {
        HashSet::new()
    }

    #[test]
    fn all_four_cases() {
        let st = [
            stored(1, A, B, "perceptual", 90.0, 90.0),
            stored(2, A, C, "partial", 95.0, 20.0),
            stored(3, A, "01JD80A2B4C6D8E0F1G3H5J7KA", "perceptual", 90.0, 90.0),
        ];
        let cands = [
            cand(B, "perceptual", 90.0, 90.0),
            cand(C, "perceptual", 95.0, 90.0),
            cand("01JD80A2B4C6D8E0F1G3H5J7KB", "exact", 100.0, 100.0),
        ];
        let out = diff_pairs(A, &st, &none(), &cands);
        let kinds: Vec<_> = out.iter().map(|p| (p.duplicate_id, p.change)).collect();
        assert_eq!(
            kinds,
            [
                (Some(1), Change::Unchanged),
                (Some(2), Change::Changed),
                (Some(3), Change::Dropped),
                (None, Change::Added),
            ]
        );
        assert!(out[2].after.is_none() && out[2].before.is_some());
        assert!(out[3].before.is_none() && out[3].after.is_some());
        assert_eq!(out[1].before.as_ref().unwrap().match_type, "partial");
        assert_eq!(out[1].after.as_ref().unwrap().match_type, "perceptual");
    }

    #[test]
    fn percent_tolerance_is_0_05() {
        let st = [stored(1, A, B, "perceptual", 90.0, 90.0)];
        let within = diff_pairs(A, &st, &none(), &[cand(B, "perceptual", 90.05, 89.95)]);
        assert_eq!(within[0].change, Change::Unchanged);
        let beyond = diff_pairs(A, &st, &none(), &[cand(B, "perceptual", 90.2, 90.0)]);
        assert_eq!(beyond[0].change, Change::Changed);
    }

    #[test]
    fn reversed_pair_is_matched_with_swapped_percentages() {
        // Gespeichert aus Sicht von B (neu) gegen A (Bestand): 95 % von B in A, 20 % von A in B.
        let st = [stored(7, B, A, "partial", 95.0, 20.0)];
        let out = diff_pairs(A, &st, &none(), &[cand(B, "partial", 20.0, 95.0)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].change, Change::Unchanged);
        assert_eq!(out[0].duplicate_id, Some(7));
        assert_eq!(out[0].other_video_id, B);
        assert_eq!(out[0].before.as_ref().unwrap().query_match_pct, 20.0);
    }

    #[test]
    fn resolved_pair_is_not_reported_as_added() {
        let known: HashSet<String> = [B.to_owned()].into();
        let out = diff_pairs(
            A,
            &[],
            &known,
            &[
                cand(B, "exact", 100.0, 100.0),
                cand(C, "exact", 100.0, 100.0),
            ],
        );
        assert_eq!(out.len(), 1);
        assert_eq!(
            (out[0].change, out[0].other_video_id.as_str()),
            (Change::Added, C)
        );
    }

    #[test]
    fn no_candidates_drops_everything() {
        let st = [
            stored(2, A, C, "exact", 100.0, 100.0),
            stored(1, A, B, "exact", 100.0, 100.0),
        ];
        let out = diff_pairs(A, &st, &none(), &[]);
        assert_eq!(
            out.iter().map(|p| p.duplicate_id).collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
        assert!(out.iter().all(|p| p.change == Change::Dropped));
    }
}
