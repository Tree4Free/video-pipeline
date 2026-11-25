//! Event-Log: `GET /events`, `GET /events/{event_id}` (lesend).

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::Value;

use super::AppState;
use super::error::ApiError;
use super::model::{envelope, normalize_rfc3339};
use super::paging::{ApiPage, PageParams, api_page};
use super::query::QueryParams;
use crate::db::events::{self, EventFilter};
use crate::db::{Page, SortDirection, videos};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/events", get(search))
        .route("/events/{event_id}", get(get_event))
}

/// Query → Filter. `video_id` bleibt getrennt, weil es erst in der DB aufgelöst wird.
fn parse_filter(q: &QueryParams) -> Result<(EventFilter, Option<i64>), ApiError> {
    let mut f = EventFilter::default();
    for t in q.all("type").into_iter().filter(|t| !t.is_empty()) {
        match t.strip_suffix('*') {
            Some(prefix) => f.type_prefixes.push(prefix.to_owned()),
            None => f.types.push(t.to_owned()),
        }
    }
    if let Some(s) = q.get("service") {
        f.source_prefix = Some(format!("{s}@"));
    }
    f.source = q.get("source").map(str::to_owned);
    if let Some(c) = q.get("correlation_id") {
        let ulid = c
            .parse::<ulid::Ulid>()
            .map_err(|_| ApiError::bad_request("invalid `correlation_id`"))?;
        f.correlation_id = Some(ulid.to_string());
    }
    f.time_from = q.get("from").map(normalize_rfc3339).transpose()?;
    f.time_to = q.get("to").map(normalize_rfc3339).transpose()?;
    f.data_contains = q.get("q").filter(|s| !s.is_empty()).map(str::to_owned);
    f.direction = match q.get("order") {
        None | Some("desc") => SortDirection::Desc,
        Some("asc") => SortDirection::Asc,
        Some(_) => return Err(ApiError::bad_request("`order` must be `asc` or `desc`")),
    };
    let video_id = q.get_parsed::<i64>("video_id")?;
    Ok((f, video_id))
}

async fn search(
    State(state): State<AppState>,
    q: QueryParams,
) -> Result<Json<ApiPage<Value>>, ApiError> {
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let (filter, video_id) = parse_filter(&q)?;
    let found = state
        .readers
        .read(move |conn| {
            let mut f = filter;
            if let Some(id) = video_id {
                // Unbekanntes Video oder widersprüchliche correlation_id → leeres Ergebnis.
                let Some(v) = videos::get(conn, id)? else {
                    return Ok(None);
                };
                if f.correlation_id
                    .as_ref()
                    .is_some_and(|c| *c != v.correlation_id)
                {
                    return Ok(None);
                }
                f.correlation_id = Some(v.correlation_id);
            }
            events::list(conn, &f, page).map(Some)
        })
        .await?;
    let found = found.unwrap_or(Page {
        items: Vec::new(),
        total: 0,
        limit: page.limit,
        offset: page.offset,
    });
    Ok(Json(api_page(found, envelope)?))
}

async fn get_event(
    State(state): State<AppState>,
    Path(event_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = event_id
        .parse::<ulid::Ulid>()
        .map_err(|_| ApiError::bad_request("invalid event id"))?
        .to_string();
    let rec = state
        .readers
        .read(move |conn| events::get(conn, &id))
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(envelope(rec)?))
}
