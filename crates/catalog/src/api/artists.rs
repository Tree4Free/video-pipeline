//! Künstler: `GET /artists`, `GET /artists/{artist_id}`, `GET /artists/prerun` (lesend).

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::Connection;
use serde_json::{Value, json};
use vp_common::generated::ArtistPrerunCompletedV1;
use vp_sorter::naming::{MatchConfig, SorterConfig, fold, letter_group};

use super::AppState;
use super::error::ApiError;
use super::paging::{ApiPage, PageParams};
use super::query::QueryParams;
use crate::db::artists::{self, Artist};
use crate::db::{DbError, events};

pub fn routes() -> Router<AppState> {
    // `/artists/prerun` ist ein fester Pfad und hat in axum Vorrang vor `{artist_id}`.
    Router::new()
        .route("/artists", get(list))
        .route("/artists/prerun", get(prerun))
        .route("/artists/{artist_id}", get(get_artist))
}

#[derive(Debug, Clone, Copy)]
enum Sort {
    Name(bool),
    VideoCount(bool),
    CreatedAt(bool),
}

fn parse_sort(q: &QueryParams) -> Result<Sort, ApiError> {
    Ok(match q.get("sort") {
        None | Some("name") => Sort::Name(false),
        Some("-name") => Sort::Name(true),
        Some("video_count") => Sort::VideoCount(false),
        Some("-video_count") => Sort::VideoCount(true),
        Some("created_at") => Sort::CreatedAt(false),
        Some("-created_at") => Sort::CreatedAt(true),
        Some(_) => {
            return Err(ApiError::bad_request(
                "`sort` must be one of name, -name, video_count, -video_count, created_at, -created_at",
            ));
        }
    })
}

fn group_of(name: &str) -> String {
    letter_group(name, &SorterConfig::default())
}

/// `Artist` (OpenAPI). Der Anzeigename eines Alias wird nicht gespeichert, daher gilt der
/// normalisierte Schlüssel für beide Felder.
pub(crate) fn artist_json(
    conn: &Connection,
    a: &Artist,
    video_count: u64,
) -> Result<Value, DbError> {
    let aliases: Vec<Value> = artists::aliases(conn, a.id)?
        .into_iter()
        .map(|k| json!({ "alias": k, "alias_key": k }))
        .collect();
    Ok(json!({
        "id": a.id,
        "name": a.name,
        "match_key": a.match_key,
        "group": group_of(&a.name),
        "aliases": aliases,
        "source": a.source,
        "video_count": video_count,
        "created_at": a.created_at,
    }))
}

async fn list(
    State(state): State<AppState>,
    q: QueryParams,
) -> Result<Json<ApiPage<Value>>, ApiError> {
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let sort = parse_sort(&q)?;
    let needle = q
        .get("q")
        .filter(|s| !s.is_empty())
        .map(|s| fold(s, MatchConfig::default()));
    let group = q.get("group").filter(|s| !s.is_empty()).map(str::to_owned);
    let (rows, total) = state
        .readers
        .read(move |conn| {
            let counts = artists::video_counts(conn)?;
            let mut all: Vec<(Artist, u64)> = Vec::new();
            for a in artists::list(conn)? {
                if group.as_deref().is_some_and(|g| group_of(&a.name) != g) {
                    continue;
                }
                if let Some(n) = &needle {
                    let mut hit = fold(&a.name, MatchConfig::default()).contains(n.as_str());
                    if !hit {
                        hit = artists::aliases(conn, a.id)?
                            .iter()
                            .any(|k| fold(k, MatchConfig::default()).contains(n.as_str()));
                    }
                    if !hit {
                        continue;
                    }
                }
                let count = counts.get(&a.id).copied().unwrap_or(0);
                all.push((a, count));
            }
            all.sort_by(|(a, ac), (b, bc)| {
                let (ord, desc) = match sort {
                    Sort::Name(d) => (a.name.to_lowercase().cmp(&b.name.to_lowercase()), d),
                    Sort::VideoCount(d) => (ac.cmp(bc), d),
                    Sort::CreatedAt(d) => (a.created_at.cmp(&b.created_at), d),
                };
                (if desc { ord.reverse() } else { ord }).then(a.id.cmp(&b.id))
            });
            let total = all.len() as u64;
            let mut items = Vec::new();
            for (a, count) in all
                .into_iter()
                .skip(usize::try_from(page.offset).unwrap_or(usize::MAX))
                .take(page.limit as usize)
            {
                items.push(artist_json(conn, &a, count)?);
            }
            Ok((items, total))
        })
        .await?;
    let next = page.offset + rows.len() as u64;
    Ok(Json(ApiPage {
        next_cursor: (!rows.is_empty() && next < total).then(|| super::paging::encode_cursor(next)),
        items: rows,
        total,
    }))
}

async fn get_artist(
    State(state): State<AppState>,
    Path(artist_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = artist_id
        .parse::<i64>()
        .ok()
        .filter(|id| *id >= 1)
        .ok_or_else(|| ApiError::bad_request("invalid artist id"))?;
    let found = state
        .readers
        .read(move |conn| {
            let Some(a) = artists::get(conn, id)? else {
                return Ok(None);
            };
            let n = artists::video_count(conn, id)?;
            Ok(Some(artist_json(conn, &a, n)?))
        })
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(found))
}

/// `PrerunResult` (OpenAPI): `running`, solange das letzte Command neuer ist als das letzte
/// Ergebnis, sonst `completed`. `failed` kennt die Pipeline nicht (kein Event dafür).
async fn prerun(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let result = state
        .readers
        .read(|conn| {
            let cmd = events::last_of_type(conn, "artist.prerun")?;
            let done = events::last_of_type(conn, "artist.prerun_completed")?;
            if cmd.is_none() && done.is_none() {
                return Ok(None);
            }
            if events::artist_prerun_running(conn)?
                && let Some(c) = cmd
            {
                return Ok(Some(Ok(json!({
                    "status": "running",
                    "command_id": c.id,
                    "started_at": c.time,
                    "completed_at": null,
                    "candidates": [],
                }))));
            }
            let Some(done) = done else { return Ok(None) };
            let started = match done.causation_id.as_deref() {
                Some(id) => events::get(conn, id)?,
                None => None,
            }
            .or(cmd);
            Ok(Some(completed_json(&done, started.as_ref())))
        })
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(result?))
}

fn completed_json(
    done: &events::EventRecord,
    cmd: Option<&events::EventRecord>,
) -> Result<Value, ApiError> {
    let d: ArtistPrerunCompletedV1 = serde_json::from_str(&done.data)
        .map_err(|e| ApiError::Internal(format!("event {} has invalid data: {e}", done.id)))?;
    let candidates: Vec<Value> = d
        .candidates
        .iter()
        .map(|c| {
            json!({
                "name": c.name.to_string(),
                "file_count": c.count.get(),
                "examples": c.examples.iter().map(|e| e.to_string()).collect::<Vec<_>>(),
                "known": c.known,
            })
        })
        .collect();
    let mut out = json!({
        "status": "completed",
        "completed_at": done.time,
        "files_scanned": d.files_scanned,
        "candidates": candidates,
        "unorganized_forecast": d.unorganized_forecast,
        "unorganized_examples": d.unorganized_examples.iter().map(|e| e.to_string()).collect::<Vec<_>>(),
    });
    if let (Some(c), Some(obj)) = (cmd, out.as_object_mut()) {
        obj.insert("command_id".into(), json!(c.id));
        obj.insert("started_at".into(), json!(c.time));
    }
    Ok(out)
}
