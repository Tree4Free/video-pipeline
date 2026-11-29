//! Unsortiert: `GET /unsorted`, `GET /unsorted/suggestions` (lesend).

use axum::routing::get;
use axum::{Json, Router, extract::State};
use serde_json::{Value, json};

use super::AppState;
use super::error::ApiError;
use super::model::video_summary;
use super::paging::{ApiPage, PageParams, api_page};
use super::query::QueryParams;
use crate::db::sort_info::{self, SortInfoFilter};
use crate::db::{DbError, Page, artists, events, videos};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/unsorted", get(list))
        .route("/unsorted/suggestions", get(suggestions))
}

fn parse_bool(q: &QueryParams, key: &str) -> Result<Option<bool>, ApiError> {
    match q.get(key) {
        None => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(_) => Err(ApiError::bad_request(format!(
            "`{key}` must be true or false"
        ))),
    }
}

fn parse_filter(q: &QueryParams) -> Result<SortInfoFilter, ApiError> {
    let has_suggestion = parse_bool(q, "has_suggestion")?;
    let suggested = q.get_parsed::<i64>("suggested_artist_id")?;
    if suggested.is_some_and(|id| id < 1) {
        return Err(ApiError::bad_request("invalid `suggested_artist_id`"));
    }
    Ok(SortInfoFilter {
        unorganized_only: true,
        with_suggestion_only: has_suggestion == Some(true),
        without_suggestion_only: has_suggestion == Some(false),
        suggested_artist_id: suggested,
        title_like: q.get("q").filter(|s| !s.is_empty()).map(str::to_owned),
        artist_id: None,
    })
}

fn artist_ref(conn: &rusqlite::Connection, id: i64) -> Result<Option<Value>, DbError> {
    Ok(artists::get(conn, id)?.map(|a| json!({ "id": a.id, "name": a.name })))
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
            let found = sort_info::list(conn, &filter, page)?;
            let mut items = Vec::with_capacity(found.items.len());
            for s in found.items {
                let Some(video) = videos::get(conn, s.video_id)? else {
                    continue;
                };
                let inbox = events::ingested_inbox_relpath(conn, &video.correlation_id)?;
                let suggestion = match s.suggested_artist_id {
                    Some(id) => artist_ref(conn, id)?
                        .map(|artist| json!({ "artist": artist, "title": s.title })),
                    None => None,
                };
                items.push(json!({
                    "video": video_summary(&video, None, Some(&s.title), None),
                    "inbox_relpath": inbox,
                    "title": s.title,
                    "suggestion": suggestion,
                }));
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

async fn suggestions(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let items = state
        .readers
        .read(|conn| {
            let mut items = Vec::new();
            for (artist_id, video_ids) in sort_info::suggestion_groups(conn)? {
                if let Some(artist) = artist_ref(conn, artist_id)? {
                    items.push(json!({ "artist": artist, "video_ids": video_ids }));
                }
            }
            Ok(items)
        })
        .await?;
    Ok(Json(json!({ "items": items })))
}
