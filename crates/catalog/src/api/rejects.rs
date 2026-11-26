//! Rejects: `GET /rejects`, `GET /rejects/{reject_id}` (lesend).

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::Connection;
use serde_json::{Value, json};

use super::AppState;
use super::error::ApiError;
use super::paging::{ApiPage, PageParams, api_page};
use super::query::QueryParams;
use crate::db::rejects::{self, Reject, RejectFilter, ResolvedFilter};
use crate::db::{DbError, events, videos};

/// Gültige `reason_code`-Werte (Design-Doc 5.2).
const REASONS: [&str; 9] = [
    "UNSUPPORTED_EXTENSION",
    "PROBE_FAILED",
    "NO_VIDEO_STREAM",
    "TOO_SHORT",
    "HASH_FAILED",
    "ENCODE_FAILED",
    "VERIFY_FAILED",
    "SORT_NO_RULE",
    "MANUAL",
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/rejects", get(list))
        .route("/rejects/{reject_id}", get(get_reject))
}

fn parse_filter(q: &QueryParams) -> Result<RejectFilter, ApiError> {
    let mut reason_codes = Vec::new();
    for c in q.all("reason_code") {
        if !REASONS.contains(&c) {
            return Err(ApiError::bad_request(format!(
                "invalid `reason_code` {c:?}"
            )));
        }
        reason_codes.push(c.to_owned());
    }
    let resolved = match q.get("resolved") {
        None | Some("open") => ResolvedFilter::Open,
        Some("RETRIED") => ResolvedFilter::Retried,
        Some("DELETED") => ResolvedFilter::Deleted,
        Some("any") => ResolvedFilter::Any,
        Some(_) => {
            return Err(ApiError::bad_request(
                "`resolved` must be one of open, RETRIED, DELETED, any",
            ));
        }
    };
    Ok(RejectFilter {
        resolved,
        service: q
            .get("service")
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        reason_codes,
        video_id: None,
    })
}

/// Dateiname aus dem Video, sonst aus dem auslösenden Event.
fn original_name(conn: &Connection, r: &Reject) -> Result<Option<String>, DbError> {
    if let Some(v) = r
        .video_id
        .map(|id| videos::get(conn, id))
        .transpose()?
        .flatten()
    {
        return Ok(Some(v.original_name));
    }
    let Some(ev) = r
        .event_id
        .as_deref()
        .map(|id| events::get(conn, id))
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    Ok(serde_json::from_str::<Value>(&ev.data)
        .ok()
        .and_then(|d| d.get("original_name")?.as_str().map(str::to_owned)))
}

/// `Reject` (OpenAPI).
fn reject_json(r: Reject, original_name: Option<String>) -> Value {
    json!({
        "id": r.id,
        "video_id": r.video_id,
        "original_name": original_name,
        "file_path": r.file_path,
        "reason_code": r.reason_code,
        "reason_detail": r.reason_detail,
        "service": r.service,
        "event_id": r.event_id,
        "created_at": r.created_at,
        "resolved": r.resolved,
    })
}

async fn list(
    State(state): State<AppState>,
    q: QueryParams,
) -> Result<Json<ApiPage<Value>>, ApiError> {
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let filter = parse_filter(&q)?;
    let found = state
        .readers
        .read(move |conn| {
            let found = rejects::list(conn, &filter, page)?;
            let mut items = Vec::with_capacity(found.items.len());
            for r in found.items {
                let name = original_name(conn, &r)?;
                items.push(reject_json(r, name));
            }
            Ok(crate::db::Page {
                items,
                total: found.total,
                limit: found.limit,
                offset: found.offset,
            })
        })
        .await?;
    Ok(Json(api_page(found, Ok)?))
}

async fn get_reject(
    State(state): State<AppState>,
    Path(reject_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = reject_id
        .parse::<i64>()
        .ok()
        .filter(|id| *id >= 1)
        .ok_or_else(|| ApiError::bad_request("invalid reject id"))?;
    let found = state
        .readers
        .read(move |conn| {
            let Some(r) = rejects::get(conn, id)? else {
                return Ok(None);
            };
            let name = original_name(conn, &r)?;
            Ok(Some(reject_json(r, name)))
        })
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(found))
}
