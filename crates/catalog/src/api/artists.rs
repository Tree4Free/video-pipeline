//! Künstler: lesend (`GET /artists`, `/artists/{artist_id}`, `/artists/prerun`) und schreibend
//! (anlegen, umbenennen, zusammenführen, löschen, Aliasse).
//!
//! Die Schreib-Endpunkte veröffentlichen ein *Event* (kein Command): Der Catalog prüft selbst,
//! veröffentlicht `vp.artist.added`/`renamed`/`merged` und projiziert es sofort selbst
//! (`projection::apply`, idempotent über die Event-ID), damit die Antwort den neuen Zustand
//! zeigt. Die reguläre Zustellung über den Consumer findet das Event danach als Duplikat vor.
//! `DELETE /artists/{id}` und die Alias-Endpunkte folgen demselben Muster.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use vp_common::generated::{
    ArtistAddedV1, ArtistAliasAddedV1, ArtistAliasRemovedV1, ArtistMergedV1, ArtistName,
    ArtistPrerunCompletedV1, ArtistRemovedV1, ArtistRenamedV1, ArtistSource, Envelope, MatchKey,
};
use vp_common::nats::EventContext;
use vp_common::paths::nfc;

use super::AppState;
use super::actions::{body, user};
use super::commands::{CommandContext, idempotent_value, publish_event};
use super::error::ApiError;
use super::paging::{ApiPage, PageParams};
use super::query::QueryParams;
use crate::db::artists::{self, Artist};
use crate::db::{DbError, events};
use crate::naming::Naming;

pub fn routes() -> Router<AppState> {
    // `/artists/prerun` ist ein fester Pfad und hat in axum Vorrang vor `{artist_id}`.
    Router::new()
        .route("/artists", get(list).post(create_artist))
        .route("/artists/prerun", get(prerun))
        .route(
            "/artists/{artist_id}",
            get(get_artist).patch(rename_artist).delete(delete_artist),
        )
        .route("/artists/{artist_id}/merge", post(merge_artist))
        .route("/artists/{artist_id}/aliases", post(add_alias))
        .route("/artists/{artist_id}/aliases/{alias}", delete(remove_alias))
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

/// `Artist` (OpenAPI). Der Anzeigename eines Alias wird nicht gespeichert, daher gilt der
/// normalisierte Schlüssel für beide Felder.
pub(crate) fn artist_json(
    conn: &Connection,
    naming: &Naming,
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
        "group": naming.letter_group(&a.name),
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
    let naming = state.naming.get();
    let needle = q.get("q").filter(|s| !s.is_empty()).map(|s| naming.fold(s));
    let group = q.get("group").filter(|s| !s.is_empty()).map(str::to_owned);
    let (rows, total) = state
        .readers
        .read(move |conn| {
            let counts = artists::video_counts(conn)?;
            let mut all: Vec<(Artist, u64)> = Vec::new();
            for a in artists::list(conn)? {
                if group
                    .as_deref()
                    .is_some_and(|g| naming.letter_group(&a.name) != g)
                {
                    continue;
                }
                if let Some(n) = &needle {
                    let mut hit = naming.fold(&a.name).contains(n.as_str());
                    if !hit {
                        hit = artists::aliases(conn, a.id)?
                            .iter()
                            .any(|k| naming.fold(k).contains(n.as_str()));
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
                items.push(artist_json(conn, &naming, &a, count)?);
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

fn parse_artist_id(raw: &str) -> Result<i64, ApiError> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id >= 1)
        .ok_or_else(|| ApiError::bad_request("invalid artist id"))
}

async fn get_artist(
    State(state): State<AppState>,
    Path(artist_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = parse_artist_id(&artist_id)?;
    let naming = state.naming.get();
    let found = state
        .readers
        .read(move |conn| {
            let Some(a) = artists::get(conn, id)? else {
                return Ok(None);
            };
            let n = artists::video_count(conn, id)?;
            Ok(Some(artist_json(conn, &naming, &a, n)?))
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

// ───────────────────────────── Schreiben ─────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    name: String,
    aliases: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameRequest {
    name: String,
    #[serde(default = "default_true")]
    keep_old_name_as_alias: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasRequest {
    alias: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeRequest {
    into_artist_id: i64,
}

/// Name (oder Alias) wie ihn Sorter und Ordnername erwarten: NFC, getrimmt, nicht leer, ohne
/// Pfadtrenner und Steuerzeichen (der Name wird zum Ordnernamen).
pub(super) fn clean_name(raw: &str, what: &str) -> Result<ArtistName, ApiError> {
    let name = nfc(raw.trim());
    if name.is_empty() {
        return Err(ApiError::bad_request(format!("{what} must not be empty")));
    }
    if name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return Err(ApiError::bad_request(format!(
            "{what} must not contain path separators or control characters"
        )));
    }
    ArtistName::try_from(name.as_str()).map_err(|e| ApiError::bad_request(format!("{what}: {e}")))
}

pub(super) fn match_key(naming: &Naming, name: &str) -> Result<MatchKey, ApiError> {
    let key = naming.fold(name);
    MatchKey::try_from(key.as_str())
        .map_err(|_| ApiError::bad_request("name yields an empty comparison key"))
}

/// Publishes `payload` and projects the envelope right away (no artist lookup afterwards).
pub(super) async fn publish_and_apply<M: vp_common::message::Message>(
    state: &AppState,
    payload: M,
    requested_by: &str,
) -> Result<Envelope, ApiError> {
    let env = publish_event(state, payload, EventContext::origin()).await?;
    tracing::info!(event = %*env.id, subject = M::SUBJECT, requested_by, "artist event published");
    let naming = state.naming.get();
    let env_id = env.id.to_string();
    let published = env.clone();
    state
        .writer
        .transaction(move |tx| {
            crate::projection::apply(tx, &env, &naming)
                .map(|_| ())
                .map_err(|e| match e {
                    crate::projection::ProjectionError::Db(d) => d,
                    other => DbError::Task(other.to_string()),
                })
        })
        .await
        .map_err(|e| {
            ApiError::Internal(format!(
                "event {env_id} published but projection failed: {e}"
            ))
        })?;
    Ok(published)
}

/// Veröffentlicht `payload`, projiziert den Umschlag sofort und liefert `Artist` zu `id_of`.
async fn publish_and_project<M: vp_common::message::Message>(
    state: &AppState,
    payload: M,
    requested_by: &str,
    id_of: impl FnOnce(&Connection) -> Result<i64, DbError> + Send + 'static,
) -> Result<Value, ApiError> {
    let env = publish_event(state, payload, EventContext::origin()).await?;
    tracing::info!(event = %*env.id, subject = M::SUBJECT, requested_by, "artist event published");
    let naming = state.naming.get();
    let env_id = env.id.to_string();
    let env_for_bus = env.clone();
    let (value, outcome, video) = state
        .writer
        .transaction(move |tx| {
            let (outcome, video) =
                crate::projection::apply_described(tx, &env, &naming).map_err(|e| match e {
                    crate::projection::ProjectionError::Db(d) => d,
                    other => DbError::Task(other.to_string()),
                })?;
            let id = id_of(tx)?;
            let Some(a) = artists::get(tx, id)? else {
                return Err(DbError::Task(format!(
                    "artist {id} missing after projection"
                )));
            };
            let n = artists::video_count(tx, id)?;
            Ok((artist_json(tx, &naming, &a, n)?, outcome, video))
        })
        .await
        .map_err(|e| {
            // The event is in the stream; the regular consumer projects it later.
            ApiError::Internal(format!(
                "event {env_id} published but projection failed: {e}"
            ))
        })?;
    // After the commit; the consumer sees a duplicate later and stays silent.
    if outcome == crate::projection::Outcome::Stored {
        state.events.publish(crate::live::events::StoredEvent {
            envelope: env_for_bus,
            video,
        });
    }
    Ok(value)
}

fn json_response(status: StatusCode, location: Option<String>, value: Value) -> Response {
    let mut resp = (status, Json(value)).into_response();
    if let Some(l) = location
        && let Ok(v) = header::HeaderValue::from_str(&l)
    {
        resp.headers_mut().insert(header::LOCATION, v);
    }
    resp
}

async fn create_artist(
    State(state): State<AppState>,
    ctx: CommandContext,
    b: Bytes,
) -> Result<Response, ApiError> {
    let value = idempotent_value(&state, &ctx, "artist-create", || async {
        let req: CreateRequest = body(&b)?;
        let name = clean_name(&req.name, "name")?;
        let naming = state.naming.get();
        let key = match_key(&naming, &name)?;
        let mut aliases: Vec<ArtistName> = Vec::new();
        for raw in req.aliases.iter().flatten() {
            let alias = clean_name(raw, "alias")?;
            if !aliases.contains(&alias) {
                aliases.push(alias);
            }
        }
        let (n, k) = (name.to_string(), key.to_string());
        let alias_keys: Vec<String> = aliases.iter().map(|a| naming.fold(a)).collect();
        let clash = state
            .readers
            .read(move |conn| {
                if artists::get_by_name(conn, &n)?.is_some() {
                    return Ok(Some(format!("artist `{n}` already exists")));
                }
                if let Some(o) = artists::find_by_key(conn, &k)? {
                    return Ok(Some(format!("name collides with artist `{}`", o.name)));
                }
                for ak in &alias_keys {
                    if let Some(o) = artists::find_by_key(conn, ak)? {
                        return Ok(Some(format!("alias belongs to artist `{}`", o.name)));
                    }
                }
                Ok(None)
            })
            .await?;
        if let Some(msg) = clash {
            return Err(ApiError::Conflict(msg));
        }
        let payload = ArtistAddedV1 {
            aliases: (!aliases.is_empty()).then_some(aliases),
            match_key: key.clone(),
            name: name.clone(),
            source: ArtistSource::Manual,
        };
        let by = user(&ctx)?;
        let name_s = name.to_string();
        publish_and_project(&state, payload, &by, move |tx| {
            artists::get_by_name(tx, &name_s)?
                .map(|a| a.id)
                .ok_or_else(|| DbError::Task(format!("artist `{name_s}` not projected")))
        })
        .await
    })
    .await?;
    let location = value["id"]
        .as_i64()
        .map(|id| format!("/api/v1/artists/{id}"));
    Ok(json_response(StatusCode::CREATED, location, value))
}

async fn rename_artist(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(artist_id): Path<String>,
    b: Bytes,
) -> Result<Response, ApiError> {
    let id = parse_artist_id(&artist_id)?;
    let value = idempotent_value(&state, &ctx, &format!("artist-rename-{id}"), || async {
        let req: RenameRequest = body(&b)?;
        let new_name = clean_name(&req.name, "name")?;
        let naming = state.naming.get();
        let key = match_key(&naming, &new_name)?;
        let (n, k, nm) = (new_name.to_string(), key.to_string(), naming.clone());
        let found = state
            .readers
            .read(move |conn| {
                let Some(a) = artists::get(conn, id)? else {
                    return Ok(None);
                };
                let clash = match artists::get_by_name(conn, &n)? {
                    Some(o) if o.id != id => Some(o.name),
                    _ => match artists::find_by_key(conn, &k)? {
                        Some(o) if o.id != id => Some(o.name),
                        _ => None,
                    },
                };
                let current = if a.name == n {
                    let count = artists::video_count(conn, id)?;
                    Some(artist_json(conn, &nm, &a, count)?)
                } else {
                    None
                };
                Ok(Some((a, clash, current)))
            })
            .await?
            .ok_or(ApiError::NotFound)?;
        let (old, clash, unchanged) = found;
        if let Some(other) = clash {
            return Err(ApiError::Conflict(format!(
                "name collides with artist `{other}`"
            )));
        }
        if let Some(v) = unchanged {
            return Ok(v);
        }
        let old_name = ArtistName::try_from(old.name.as_str())
            .map_err(|e| ApiError::Internal(format!("stored artist name invalid: {e}")))?;
        let payload = ArtistRenamedV1 {
            keep_old_name_as_alias: req.keep_old_name_as_alias,
            moves: Vec::new(),
            match_key: key,
            new_name,
            old_name,
        };
        let by = user(&ctx)?;
        publish_and_project(&state, payload, &by, move |_| Ok(id)).await
    })
    .await?;
    Ok(json_response(StatusCode::OK, None, value))
}

async fn merge_artist(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(artist_id): Path<String>,
    b: Bytes,
) -> Result<Response, ApiError> {
    let id = parse_artist_id(&artist_id)?;
    let value = idempotent_value(&state, &ctx, &format!("artist-merge-{id}"), || async {
        let req: MergeRequest = body(&b)?;
        let into = req.into_artist_id;
        if into < 1 {
            return Err(ApiError::bad_request("invalid `into_artist_id`"));
        }
        if into == id {
            return Err(ApiError::bad_request("cannot merge an artist into itself"));
        }
        let (source, target) = state
            .readers
            .read(move |conn| Ok((artists::get(conn, id)?, artists::get(conn, into)?)))
            .await?;
        let (Some(source), Some(target)) = (source, target) else {
            return Err(ApiError::NotFound);
        };
        let name = |n: &str| {
            ArtistName::try_from(n)
                .map_err(|e| ApiError::Internal(format!("stored artist name invalid: {e}")))
        };
        let payload = ArtistMergedV1 {
            moves: Vec::new(),
            source_names: vec![name(&source.name)?],
            target_name: name(&target.name)?,
        };
        let by = user(&ctx)?;
        publish_and_project(&state, payload, &by, move |_| Ok(into)).await
    })
    .await?;
    Ok(json_response(StatusCode::OK, None, value))
}

async fn delete_artist(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(artist_id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_artist_id(&artist_id)?;
    idempotent_value(&state, &ctx, &format!("artist-delete-{id}"), || async {
        let (artist, videos) = state
            .readers
            .read(move |conn| {
                let a = artists::get(conn, id)?;
                let n = artists::video_count(conn, id)?;
                Ok((a, n))
            })
            .await?;
        let artist = artist.ok_or(ApiError::NotFound)?;
        if videos > 0 {
            return Err(ApiError::Conflict(format!(
                "artist `{}` still has {videos} video(s); merge instead",
                artist.name
            )));
        }
        let payload = ArtistRemovedV1 {
            match_key: MatchKey::try_from(artist.match_key.as_str())
                .map_err(|e| ApiError::Internal(format!("stored match_key invalid: {e}")))?,
            name: stored_name(&artist.name)?,
        };
        let by = user(&ctx)?;
        publish_and_apply(&state, payload, &by).await?;
        Ok(Value::Null)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(super) fn stored_name(n: &str) -> Result<ArtistName, ApiError> {
    ArtistName::try_from(n)
        .map_err(|e| ApiError::Internal(format!("stored artist name invalid: {e}")))
}

async fn add_alias(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(artist_id): Path<String>,
    b: Bytes,
) -> Result<Response, ApiError> {
    let id = parse_artist_id(&artist_id)?;
    let req: AliasRequest = body(&b)?;
    let alias = clean_name(&req.alias, "alias")?;
    let naming = state.naming.get();
    let key = match_key(&naming, &alias)?;
    let scope = format!("artist-alias-add-{id}-{}", *key);
    let value = idempotent_value(&state, &ctx, &scope, || async {
        let (k, nm) = (key.to_string(), naming.clone());
        let (artist, clash, existing) = state
            .readers
            .read(move |conn| {
                let Some(a) = artists::get(conn, id)? else {
                    return Ok(None);
                };
                let own_alias = artists::aliases(conn, id)?.contains(&k);
                let clash = match artists::find_by_key(conn, &k)? {
                    Some(o) if o.id != id || o.match_key == k => Some(o.name),
                    _ => None,
                };
                let existing = if own_alias {
                    let n = artists::video_count(conn, id)?;
                    Some(artist_json(conn, &nm, &a, n)?)
                } else {
                    None
                };
                Ok(Some((a, clash, existing)))
            })
            .await?
            .ok_or(ApiError::NotFound)?;
        if let Some(other) = clash {
            return Err(ApiError::Conflict(format!(
                "alias collides with artist `{other}`"
            )));
        }
        if let Some(v) = existing {
            return Ok(v);
        }
        let payload = ArtistAliasAddedV1 {
            alias: alias.clone(),
            alias_key: key.clone(),
            artist_name: stored_name(&artist.name)?,
        };
        let by = user(&ctx)?;
        publish_and_project(&state, payload, &by, move |_| Ok(id)).await
    })
    .await?;
    Ok(json_response(StatusCode::CREATED, None, value))
}

async fn remove_alias(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path((artist_id, alias)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let id = parse_artist_id(&artist_id)?;
    let naming = state.naming.get();
    let key = match_key(&naming, alias.trim())?;
    let scope = format!("artist-alias-rm-{id}-{}", *key);
    let value = idempotent_value(&state, &ctx, &scope, || async {
        let k = key.to_string();
        let artist = state
            .readers
            .read(move |conn| {
                let Some(a) = artists::get(conn, id)? else {
                    return Ok(None);
                };
                Ok(artists::aliases(conn, id)?.contains(&k).then_some(a))
            })
            .await?
            .ok_or(ApiError::NotFound)?;
        let payload = ArtistAliasRemovedV1 {
            alias: ArtistName::try_from(nfc(alias.trim()).as_str()).ok(),
            alias_key: key.clone(),
            artist_name: stored_name(&artist.name)?,
        };
        let by = user(&ctx)?;
        publish_and_project(&state, payload, &by, move |_| Ok(id)).await
    })
    .await?;
    Ok(json_response(StatusCode::OK, None, value))
}
