//! Papierkorb: `GET /trash`, `GET /trash/summary` (lesend).

use axum::routing::get;
use axum::{Json, Router, extract::State};
use serde_json::{Value, json};

use super::AppState;
use super::error::ApiError;
use super::paging::{ApiPage, PageParams};
use super::query::QueryParams;
use crate::db::trash::{self, TrashEntry, TrashFilter, TrashOrder};
use crate::db::{Page, videos};

/// Gültige `kind`-Werte.
const KINDS: [&str; 4] = ["original", "replaced", "discarded_duplicate", "reject"];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/trash", get(list))
        .route("/trash/summary", get(summary))
}

fn parse_filter(q: &QueryParams) -> Result<TrashFilter, ApiError> {
    let mut kind = Vec::new();
    for k in q.all("kind") {
        if !KINDS.contains(&k) {
            return Err(ApiError::bad_request(format!("invalid `kind` {k:?}")));
        }
        kind.push(k.to_owned());
    }
    let order = match q.get("sort") {
        None | Some("-added_at") => TrashOrder::AddedDesc,
        Some("added_at") => TrashOrder::AddedAsc,
        Some("size_bytes") => TrashOrder::SizeAsc,
        Some("-size_bytes") => TrashOrder::SizeDesc,
        Some(_) => {
            return Err(ApiError::bad_request(
                "`sort` must be one of added_at, -added_at, size_bytes, -size_bytes",
            ));
        }
    };
    Ok(TrashFilter {
        in_trash_only: true,
        kind,
        video_id: None,
        order,
    })
}

fn entry_json(e: TrashEntry, original_name: Option<String>) -> Value {
    json!({
        "id": e.id,
        "video_id": e.video_id,
        "original_name": original_name,
        "path": e.path,
        "kind": e.kind,
        "size_bytes": e.size_bytes,
        "added_at": e.added_at,
    })
}

async fn list(State(state): State<AppState>, q: QueryParams) -> Result<Json<Value>, ApiError> {
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let filter = parse_filter(&q)?;
    let (found, total_size) = state
        .readers
        .read(move |conn| {
            let found = trash::list(conn, &filter, page)?;
            let mut items = Vec::with_capacity(found.items.len());
            for e in found.items {
                let name = e
                    .video_id
                    .map(|id| videos::get(conn, id))
                    .transpose()?
                    .flatten()
                    .map(|v| v.original_name);
                items.push(entry_json(e, name));
            }
            let (_, total_size) = trash::totals(conn)?;
            Ok((
                Page {
                    items,
                    total: found.total,
                    limit: found.limit,
                    offset: found.offset,
                },
                total_size,
            ))
        })
        .await?;
    let page = super::paging::api_page(found, Ok)?;
    let ApiPage {
        items,
        next_cursor,
        total,
    } = page;
    Ok(Json(json!({
        "items": items,
        "next_cursor": next_cursor,
        "total": total,
        "total_size_bytes": total_size,
    })))
}

async fn summary(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let s = state.readers.read(trash::summary).await?;
    Ok(Json(json!({
        "count": s.count,
        "total_size_bytes": s.total_size_bytes,
        "oldest_added_at": s.oldest_added_at,
        "by_kind": s.by_kind.iter().map(|(kind, count, size)| json!({
            "kind": kind, "count": count, "size_bytes": size,
        })).collect::<Vec<_>>(),
    })))
}
