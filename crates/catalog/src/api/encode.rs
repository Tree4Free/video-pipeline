//! Optional encoding (design doc 6.8, 9): rule preview (`GET /encode/preview`) and selection
//! (`POST /videos/encode`, one `vp.encode.select` per video).

use std::collections::HashSet;
use std::str::FromStr;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use vp_common::config::{ServiceConfig, effective_config};
use vp_common::generated::{
    AnalyzerConfig, EncodePolicyConfig, EncodeProfile, EncodeSelectV1, EncodeSelectV1Action,
};

use super::AppState;
use super::actions::{body, user, video_ctx, video_id};
use super::commands::{CommandAccepted, CommandContext, idempotent_value, send};
use super::error::ApiError;
use super::query::QueryParams;
use super::settings::{issues_to_error, store_err};
use super::videos::{FILTER_KEYS, parse_filter};
use crate::db::videos::{self, EncodeStatus, VideoFilter, VideoRef, VideoStatus};
use crate::encode_rules::{rule_filter, rule_query};
use crate::settings::{ConfigKey, StoreError, validate};

/// Upper bound for one selection (checked before the first command is sent).
pub const MAX_ENCODE_SELECTION: u32 = 10_000;
/// Upper bound for `video_ids`.
const MAX_VIDEO_IDS: usize = 1000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/videos/encode", post(select))
        .route("/encode/preview", get(preview))
}

// ───────────────────────────── Selection ─────────────────────────────

/// Why a video was not sent (`EncodeSelectionResult.skipped[].reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipReason {
    NotFound,
    NotInLibrary,
    AlreadyActive,
    ReencodeNotConfirmed,
    AlreadyExcluded,
    NotExcluded,
}

impl SkipReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotInLibrary => "not_in_library",
            Self::AlreadyActive => "already_active",
            Self::ReencodeNotConfirmed => "reencode_not_confirmed",
            Self::AlreadyExcluded => "already_excluded",
            Self::NotExcluded => "not_excluded",
        }
    }
}

/// Whether `action` makes sense for a video in this state.
fn eligibility(
    action: EncodeSelectV1Action,
    status: VideoStatus,
    encode: EncodeStatus,
    confirm_reencode: bool,
) -> Result<(), SkipReason> {
    if !matches!(status, VideoStatus::Stored | VideoStatus::Unorganized) {
        return Err(SkipReason::NotInLibrary);
    }
    match action {
        EncodeSelectV1Action::Queue => match encode {
            EncodeStatus::Queued | EncodeStatus::Encoding => Err(SkipReason::AlreadyActive),
            EncodeStatus::Done if !confirm_reencode => Err(SkipReason::ReencodeNotConfirmed),
            _ => Ok(()),
        },
        EncodeSelectV1Action::Exclude if encode == EncodeStatus::Excluded => {
            Err(SkipReason::AlreadyExcluded)
        }
        EncodeSelectV1Action::Exclude => Ok(()),
        EncodeSelectV1Action::Include if encode != EncodeStatus::Excluded => {
            Err(SkipReason::NotExcluded)
        }
        EncodeSelectV1Action::Include => Ok(()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectRequest {
    action: EncodeSelectV1Action,
    profile: Option<String>,
    #[serde(default)]
    confirm_reencode: bool,
    video_ids: Option<Vec<i64>>,
    filter: Option<Map<String, Value>>,
}

/// What to act on.
enum Selection {
    Ids(Vec<i64>),
    Filter(Box<VideoFilter>),
}

fn parse_selection(req: &mut SelectRequest, state: &AppState) -> Result<Selection, ApiError> {
    match (req.video_ids.take(), req.filter.take()) {
        (Some(ids), None) => {
            if ids.is_empty() || ids.len() > MAX_VIDEO_IDS || ids.iter().any(|id| *id < 1) {
                return Err(ApiError::bad_request(format!(
                    "`video_ids` must contain 1 to {MAX_VIDEO_IDS} video IDs"
                )));
            }
            let mut seen = HashSet::new();
            Ok(Selection::Ids(
                ids.into_iter().filter(|id| seen.insert(*id)).collect(),
            ))
        }
        (None, Some(filter)) => {
            let params = QueryParams::from_json_object(&filter, FILTER_KEYS)?;
            let mut f = parse_filter(&params, state)?;
            f.library_only = true;
            Ok(Selection::Filter(Box::new(f)))
        }
        _ => Err(ApiError::bad_request(
            "exactly one of `video_ids` and `filter` is required",
        )),
    }
}

/// The selected videos; `None` for IDs that do not exist (in request order).
fn load_selection(
    conn: &rusqlite::Connection,
    sel: Selection,
) -> Result<Vec<Result<VideoRef, i64>>, ApiError> {
    match sel {
        Selection::Ids(ids) => ids
            .into_iter()
            .map(|id| {
                Ok(videos::get(conn, id)?
                    .map(|v| VideoRef {
                        id: v.id,
                        correlation_id: v.correlation_id,
                        status: v.status,
                        encode_status: v.encode_status,
                    })
                    .ok_or(id))
            })
            .collect(),
        Selection::Filter(f) => {
            let found = videos::ids_matching(conn, &f, MAX_ENCODE_SELECTION + 1)?;
            if found.len() > MAX_ENCODE_SELECTION as usize {
                return Err(ApiError::bad_request(format!(
                    "selection too large (more than {MAX_ENCODE_SELECTION} videos), narrow the filter"
                )));
            }
            Ok(found.into_iter().map(Ok).collect())
        }
    }
}

async fn select(
    State(state): State<AppState>,
    ctx: CommandContext,
    b: Bytes,
) -> Result<Response, ApiError> {
    let value = idempotent_value(&state, &ctx, "encode-select", || async {
        let mut req: SelectRequest = body(&b)?;
        let profile = match req.profile.as_deref() {
            None => None,
            Some(_) if req.action != EncodeSelectV1Action::Queue => {
                return Err(ApiError::bad_request("`profile` is only valid for `queue`"));
            }
            Some(p) => Some(
                EncodeProfile::from_str(p)
                    .map_err(|_| ApiError::bad_request("`profile` is not a valid profile name"))?,
            ),
        };
        let selection = parse_selection(&mut req, &state)?;
        let loaded = state
            .readers
            .read(move |conn| Ok(load_selection(conn, selection)))
            .await??;

        let who = user(&ctx)?;
        let mut items: Vec<CommandAccepted> = Vec::new();
        let mut skipped: Vec<Value> = Vec::new();
        let mut skip = |id: i64, reason: SkipReason| {
            skipped.push(json!({ "video_id": id, "reason": reason.as_str() }));
        };
        for entry in loaded {
            let v = match entry {
                Ok(v) => v,
                Err(id) => {
                    skip(id, SkipReason::NotFound);
                    continue;
                }
            };
            if let Err(reason) =
                eligibility(req.action, v.status, v.encode_status, req.confirm_reencode)
            {
                skip(v.id, reason);
                continue;
            }
            let vid = video_id(&v.correlation_id)?;
            let cmd = EncodeSelectV1 {
                video_id: vid.clone(),
                action: req.action,
                requested_by: who.clone(),
                profile: profile.clone(),
            };
            items.push(send(&state, cmd, video_ctx(&vid)).await?);
        }
        Ok(json!({ "items": items, "skipped": skipped }))
    })
    .await?;
    Ok((StatusCode::ACCEPTED, Json(value)).into_response())
}

// ───────────────────────────── Preview ─────────────────────────────

/// Draft overrides of `encode_policy` from the query string.
fn draft_policy(q: &QueryParams) -> Result<Option<Map<String, Value>>, ApiError> {
    let mut m = Map::new();
    if let Some(mode) = q.get("mode") {
        m.insert("mode".into(), json!(mode));
    }
    if let Some(n) = q.get_parsed::<u64>("min_size_mb")? {
        m.insert("min_size_mb".into(), json!(n));
    }
    if let Some(b) = q.get_parsed::<f64>("min_bits_per_pixel")? {
        if !b.is_finite() {
            return Err(ApiError::bad_request(
                "invalid value for `min_bits_per_pixel`",
            ));
        }
        m.insert("min_bits_per_pixel".into(), json!(b));
    }
    // `skip_codecs=` (one empty value) is the empty list; absent keeps the stored list.
    let codecs = q.all("skip_codecs");
    if !codecs.is_empty() {
        let list: Vec<&str> = codecs.into_iter().filter(|c| !c.is_empty()).collect();
        m.insert("skip_codecs".into(), json!(list));
    }
    Ok((!m.is_empty()).then_some(m))
}

async fn preview(State(state): State<AppState>, q: QueryParams) -> Result<Json<Value>, ApiError> {
    let draft = draft_policy(&q)?;
    // Stored configuration; without NATS the defaults apply.
    let stored = match state.config_store.get(AnalyzerConfig::KEY).await {
        Ok(e) => e.map(|e| e.value),
        Err(StoreError::Unavailable(_)) => None,
        Err(e) => return Err(store_err(e)),
    };
    let source = if draft.is_some() { "draft" } else { "stored" };
    let raw = match (stored, draft) {
        (stored, None) => stored,
        (stored, Some(draft)) => {
            let mut overlay: Value = match stored {
                Some(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                    ApiError::Internal(format!("stored analyzer configuration is not JSON: {e}"))
                })?,
                None => json!({}),
            };
            let Some(obj) = overlay.as_object_mut() else {
                return Err(ApiError::Internal(
                    "stored analyzer configuration is not an object".into(),
                ));
            };
            let policy = obj
                .entry("encode_policy")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| ApiError::Internal("stored `encode_policy` is invalid".into()))?;
            policy.extend(draft);
            validate(ConfigKey::Analyzer, &overlay).map_err(issues_to_error)?;
            Some(serde_json::to_vec(&overlay).unwrap_or_default())
        }
    };
    let cfg: AnalyzerConfig = effective_config(raw.as_deref())
        .map_err(|e| ApiError::Internal(format!("analyzer configuration: {e}")))?;
    let policy: EncodePolicyConfig = cfg.encode_policy.unwrap_or_default();
    let filter = rule_filter(&policy);
    let (count, total_size_bytes) = match filter {
        Some(f) => {
            state
                .readers
                .read(move |conn| videos::count_and_size(conn, &f))
                .await?
        }
        None => (0, 0),
    };
    Ok(Json(json!({
        "source": source,
        "policy": policy,
        "count": count,
        "total_size_bytes": total_size_bytes,
        "filter": rule_query(&policy),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use EncodeSelectV1Action::{Exclude, Include, Queue};
    use SkipReason::*;
    use VideoStatus::{SortQueued, Stored, Unorganized};

    #[test]
    fn eligibility_table() {
        use EncodeStatus::*;
        type E = Result<(), SkipReason>;
        let cases: [(EncodeSelectV1Action, EncodeStatus, bool, E); 21] = [
            (Queue, NotEncoded, false, Ok(())),
            (Queue, Skipped, false, Ok(())),
            (Queue, Failed, false, Ok(())),
            (Queue, Excluded, false, Ok(())),
            (Queue, Done, false, Err(ReencodeNotConfirmed)),
            (Queue, Done, true, Ok(())),
            (Queue, Queued, true, Err(AlreadyActive)),
            (Queue, Encoding, true, Err(AlreadyActive)),
            (Exclude, NotEncoded, false, Ok(())),
            (Exclude, Queued, false, Ok(())),
            (Exclude, Encoding, false, Ok(())),
            (Exclude, Done, false, Ok(())),
            (Exclude, Skipped, false, Ok(())),
            (Exclude, Failed, false, Ok(())),
            (Exclude, Excluded, false, Err(AlreadyExcluded)),
            (Include, Excluded, false, Ok(())),
            (Include, NotEncoded, false, Err(NotExcluded)),
            (Include, Done, false, Err(NotExcluded)),
            (Include, Queued, false, Err(NotExcluded)),
            (Include, Failed, false, Err(NotExcluded)),
            (Include, Skipped, true, Err(NotExcluded)),
        ];
        for (action, enc, confirm, want) in cases {
            for status in [Stored, Unorganized] {
                assert_eq!(
                    eligibility(action, status, enc, confirm),
                    want,
                    "{action} {status} {enc} confirm={confirm}"
                );
            }
        }
    }

    #[test]
    fn videos_outside_the_library_are_not_eligible() {
        for status in VideoStatus::ALL {
            if matches!(status, Stored | Unorganized) {
                continue;
            }
            for action in [Queue, Exclude, Include] {
                assert_eq!(
                    eligibility(action, status, EncodeStatus::NotEncoded, true),
                    Err(NotInLibrary),
                    "{status}"
                );
            }
        }
        let _ = SortQueued;
    }

    #[test]
    fn draft_query_overrides_single_fields() {
        let q = |s: &str| QueryParams::parse(s);
        assert!(draft_policy(&q("")).unwrap().is_none());
        let d = draft_policy(&q(
            "mode=off&min_size_mb=5&min_bits_per_pixel=0.1&skip_codecs=av1&skip_codecs=hevc",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(d["mode"], "off");
        assert_eq!(d["min_size_mb"], 5);
        assert_eq!(d["min_bits_per_pixel"], 0.1);
        assert_eq!(d["skip_codecs"], json!(["av1", "hevc"]));
        // One empty value is the empty list.
        let d = draft_policy(&q("skip_codecs=")).unwrap().unwrap();
        assert_eq!(d["skip_codecs"], json!([]));
        assert!(draft_policy(&q("min_size_mb=x")).is_err());
        assert!(draft_policy(&q("min_size_mb=-1")).is_err());
        assert!(draft_policy(&q("min_bits_per_pixel=NaN")).is_err());
    }
}
