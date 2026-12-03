//! Configuration API (`/settings*`, Design-Doc 4.5).
//!
//! The current value of each key lives in the KV bucket `vp-config`; the history (user, comment,
//! operation) in the table `config_revisions`. A write validates the overlay against the JSON
//! schema, updates the KV with the expected revision (optimistic lock, `If-Match`), stores the
//! history row and publishes `vp.config.changed`, which is projected right away (event log).
//! The KV revision is a global stream sequence: revisions of one key are increasing, but not
//! consecutive.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use vp_common::config::{ServiceConfig, effective_config};
use vp_common::generated::{ConfigChangedV1, SorterConfig as GeneratedSorterConfig};
use vp_common::naming::{MatchConfig, fold};
use vp_common::nats::EventContext;
use vp_sorter::naming::{Artist, ArtistIndex, NameInput, Outcome, Rule, SorterConfig, analyze};

use super::AppState;
use super::actions::{body, user};
use super::commands::{CommandContext, publish_event};
use super::error::ApiError;
use super::paging::{ApiPage, PageParams, encode_cursor};
use super::query::QueryParams;
use crate::db::config_revisions::{self, ConfigRevision};
use crate::db::{DbError, artists};
use crate::settings::{ConfigKey, StoreError, ValidationIssue, diff_paths, validate};

const MAX_SORT_TEST_NAMES: usize = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/settings", get(list))
        .route("/settings/sorter/test", post(sort_test))
        .route("/settings/{key}", get(get_one).put(put))
        .route("/settings/{key}/history", get(history))
        .route("/settings/{key}/history/{revision}", get(get_revision))
        .route("/settings/{key}/history/{revision}/restore", post(restore))
}

fn parse_key(raw: &str) -> Result<ConfigKey, ApiError> {
    ConfigKey::parse(raw).ok_or(ApiError::NotFound)
}

fn parse_revision(raw: &str) -> Result<u64, ApiError> {
    raw.parse::<u64>()
        .ok()
        .filter(|r| *r >= 1)
        .ok_or(ApiError::NotFound)
}

pub(super) fn store_err(e: StoreError) -> ApiError {
    match e {
        StoreError::Conflict => {
            ApiError::PreconditionFailed("the configuration was changed in the meantime".into())
        }
        StoreError::Unavailable(m) => {
            tracing::warn!(error = %m, "config store unavailable");
            ApiError::CommandsUnavailable("configuration store unavailable, retry later".into())
        }
    }
}

/// `If-Match: "42"` (also `W/"42"` or bare `42`).
fn parse_if_match(headers: &HeaderMap) -> Result<Option<u64>, ApiError> {
    let Some(v) = headers.get(header::IF_MATCH) else {
        return Ok(None);
    };
    let s = v
        .to_str()
        .map_err(|_| ApiError::bad_request("invalid `If-Match`"))?
        .trim();
    let s = s.strip_prefix("W/").unwrap_or(s).trim_matches('"');
    s.parse::<u64>()
        .ok()
        .filter(|r| *r >= 1)
        .map(Some)
        .ok_or_else(|| ApiError::bad_request("`If-Match` must be a revision number"))
}

pub(super) fn issues_to_error(issues: Vec<ValidationIssue>) -> ApiError {
    let n = issues.len();
    let first = issues
        .first()
        .map(|i| {
            format!(
                "{}: {}",
                if i.pointer.is_empty() {
                    "/"
                } else {
                    &i.pointer
                },
                i.message
            )
        })
        .unwrap_or_default();
    ApiError::Unprocessable(
        format!("configuration is invalid ({n} error(s)); first: {first}"),
        issues.into_iter().map(|i| (i.pointer, i.message)).collect(),
    )
}

fn parse_value(bytes: &[u8]) -> Result<Value, ApiError> {
    serde_json::from_slice(bytes)
        .map_err(|e| ApiError::Internal(format!("stored configuration is not JSON: {e}")))
}

fn entry_json(key: ConfigKey, revision: u64, value: Value, meta: Option<&ConfigRevision>) -> Value {
    json!({
        "key": key.as_str(),
        "revision": revision,
        "value": value,
        "schema_ref": key.schema_ref(),
        "updated_at": meta.map_or_else(crate::db::now_rfc3339, |m| m.updated_at.clone()),
        "updated_by": meta.and_then(|m| m.updated_by.clone()),
        "comment": meta.and_then(|m| m.comment.clone()),
    })
}

fn with_etag(status: StatusCode, revision: u64, value: Value) -> Response {
    let mut resp = (status, Json(value)).into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("\"{revision}\"")) {
        resp.headers_mut().insert(header::ETAG, v);
    }
    resp
}

/// Current entry of `key` or `None` if the KV has no value for it.
async fn current_entry(state: &AppState, key: ConfigKey) -> Result<Option<Value>, ApiError> {
    let Some(kv) = state
        .config_store
        .get(key.as_str())
        .await
        .map_err(store_err)?
    else {
        return Ok(None);
    };
    let mut value = parse_value(&kv.value)?;
    // Retired keys of an old stored state are hidden from UI and clients (Design-Doc 4.5).
    key.strip_retired(&mut value);
    let name = key.as_str().to_owned();
    let rev = kv.revision;
    let meta = state
        .readers
        .read(move |conn| config_revisions::get(conn, &name, rev))
        .await?;
    Ok(Some(entry_json(key, kv.revision, value, meta.as_ref())))
}

/// Keys without a value in the KV are omitted (`revision` has no meaning for defaults).
async fn list(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let mut items = Vec::new();
    for key in ConfigKey::ALL {
        if let Some(e) = current_entry(&state, key).await? {
            items.push(e);
        }
    }
    Ok(Json(json!({ "items": items })))
}

async fn get_one(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let key = parse_key(&key)?;
    let entry = current_entry(&state, key)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(with_etag(
        StatusCode::OK,
        entry["revision"].as_u64().unwrap_or(0),
        entry,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteRequest {
    value: Value,
    comment: Option<String>,
}

async fn put(
    State(state): State<AppState>,
    Path(key): Path<String>,
    ctx: CommandContext,
    headers: HeaderMap,
    b: Bytes,
) -> Result<Response, ApiError> {
    let key = parse_key(&key)?;
    let req: WriteRequest = body(&b)?;
    if req
        .comment
        .as_deref()
        .is_some_and(|c| c.chars().count() > 500)
    {
        return Err(ApiError::bad_request(
            "`comment` must have at most 500 characters",
        ));
    }
    let if_match = parse_if_match(&headers)?;
    write_config(&state, &ctx, key, req.value, req.comment, if_match, None).await
}

/// Validates, writes the KV, stores the history row and publishes `vp.config.changed`.
async fn write_config(
    state: &AppState,
    ctx: &CommandContext,
    key: ConfigKey,
    mut value: Value,
    comment: Option<String>,
    if_match: Option<u64>,
    restored_from: Option<u64>,
) -> Result<Response, ApiError> {
    // Retired keys (old stored state, restored revision, outdated client) are dropped
    // before the strict validation, so they are never stored again (Design-Doc 4.5).
    key.strip_retired(&mut value);
    validate(key, &value).map_err(issues_to_error)?;
    let by = user(ctx)?;

    let current = state
        .config_store
        .get(key.as_str())
        .await
        .map_err(store_err)?;
    // Without a stored value only a first write (no `If-Match`) is allowed; otherwise the
    // revision must match the current one.
    let expected = match (&current, if_match) {
        (None, None) => None,
        (Some(c), Some(r)) if c.revision == r => Some(r),
        (None, Some(_)) => {
            return Err(ApiError::PreconditionFailed(
                "no configuration stored for this key yet, send no `If-Match`".into(),
            ));
        }
        (Some(_), None) => {
            return Err(ApiError::PreconditionFailed(
                "`If-Match` with the current revision is required".into(),
            ));
        }
        (Some(c), Some(r)) => {
            return Err(ApiError::PreconditionFailed(format!(
                "revision {r} is outdated (current: {})",
                c.revision
            )));
        }
    };
    let old_value = match &current {
        Some(c) => {
            let mut old = parse_value(&c.value)?;
            key.strip_retired(&mut old);
            old
        }
        None => Value::Object(Map::new()),
    };
    let bytes = serde_json::to_vec(&value)
        .map_err(|e| ApiError::Internal(format!("cannot serialize configuration: {e}")))?;
    let revision = state
        .config_store
        .put(key.as_str(), bytes, expected)
        .await
        .map_err(store_err)?;

    let nz = |n: u64| {
        std::num::NonZeroU64::new(n).ok_or_else(|| ApiError::Internal("KV revision 0".into()))
    };
    let payload = ConfigChangedV1 {
        changed_by: by.clone(),
        changed_paths: diff_paths(&old_value, &value)
            .into_iter()
            .map(|p| {
                p.as_str()
                    .try_into()
                    .map_err(|e| ApiError::Internal(format!("changed path `{p}`: {e}")))
            })
            .collect::<Result<_, _>>()?,
        key: key
            .as_str()
            .try_into()
            .map_err(|e| ApiError::Internal(format!("config key: {e}")))?,
        previous_revision: current.as_ref().map(|c| nz(c.revision)).transpose()?,
        restored_from_revision: restored_from.map(nz).transpose()?,
        revision: nz(revision)?,
    };
    let row = ConfigRevision {
        key: key.as_str().to_owned(),
        revision,
        value: String::from_utf8_lossy(&serde_json::to_vec(&value).unwrap_or_default())
            .into_owned(),
        updated_at: crate::db::now_rfc3339(),
        updated_by: Some(by.to_string()),
        comment,
        operation: if restored_from.is_some() {
            "restore"
        } else {
            "put"
        }
        .into(),
        restored_from,
    };
    let entry = entry_json(key, revision, value, Some(&row));

    // The KV is written. If the bus fails now, the change is live (services watch the KV), but
    // the event is missing: keep the history row and report it loudly.
    let env = match publish_event(state, payload, EventContext::origin()).await {
        Ok(env) => Some(env),
        Err(e) => {
            tracing::error!(key = key.as_str(), revision, error = %e,
                "config stored but vp.config.changed was not published");
            None
        }
    };
    let naming = state.naming.get();
    state
        .writer
        .transaction(move |tx| {
            config_revisions::insert(tx, &row)?;
            if let Some(env) = &env {
                crate::projection::apply(tx, env, &naming).map_err(|e| match e {
                    crate::projection::ProjectionError::Db(d) => d,
                    other => DbError::Task(other.to_string()),
                })?;
            }
            Ok(())
        })
        .await?;
    tracing::info!(
        key = key.as_str(),
        revision,
        by = by.as_str(),
        "configuration written"
    );
    Ok(with_etag(StatusCode::OK, revision, entry))
}

async fn history(
    State(state): State<AppState>,
    Path(key): Path<String>,
    q: QueryParams,
) -> Result<Json<ApiPage<Value>>, ApiError> {
    let key = parse_key(&key)?;
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let name = key.as_str().to_owned();
    let (rows, total) = state
        .readers
        .read(move |conn| config_revisions::list(conn, &name, page.offset, page.limit))
        .await?;
    let next = page.offset + rows.len() as u64;
    Ok(Json(ApiPage {
        next_cursor: (!rows.is_empty() && next < total).then(|| encode_cursor(next)),
        items: rows
            .into_iter()
            .map(|r| {
                json!({
                    "revision": r.revision,
                    "updated_at": r.updated_at,
                    "updated_by": r.updated_by,
                    "comment": r.comment,
                    "operation": r.operation,
                    "restored_from": r.restored_from,
                })
            })
            .collect(),
        total,
    }))
}

async fn find_revision(
    state: &AppState,
    key: ConfigKey,
    revision: u64,
) -> Result<ConfigRevision, ApiError> {
    let name = key.as_str().to_owned();
    state
        .readers
        .read(move |conn| config_revisions::get(conn, &name, revision))
        .await?
        .ok_or(ApiError::NotFound)
}

async fn get_revision(
    State(state): State<AppState>,
    Path((key, revision)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let (key, revision) = (parse_key(&key)?, parse_revision(&revision)?);
    let row = find_revision(&state, key, revision).await?;
    let value = parse_value(row.value.as_bytes())?;
    Ok(Json(entry_json(key, row.revision, value, Some(&row))))
}

async fn restore(
    State(state): State<AppState>,
    Path((key, revision)): Path<(String, String)>,
    ctx: CommandContext,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let (key, revision) = (parse_key(&key)?, parse_revision(&revision)?);
    let row = find_revision(&state, key, revision).await?;
    let value = parse_value(row.value.as_bytes())?;
    let if_match = parse_if_match(&headers)?;
    // Validated again inside: the schema may have changed since the revision was written.
    write_config(
        &state,
        &ctx,
        key,
        value,
        Some(format!("Restored revision {revision}")),
        if_match,
        Some(revision),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SortTestRequest {
    names: Vec<String>,
    config: Option<Value>,
}

/// Live test of the sorting rules with the sorter's own naming logic (`vp_sorter::naming`).
async fn sort_test(State(state): State<AppState>, b: Bytes) -> Result<Json<Value>, ApiError> {
    let req: SortTestRequest = body(&b)?;
    if req.names.is_empty() || req.names.len() > MAX_SORT_TEST_NAMES {
        return Err(ApiError::bad_request(format!(
            "`names` must contain 1 to {MAX_SORT_TEST_NAMES} entries"
        )));
    }
    if req.names.iter().any(|n| n.trim().is_empty()) {
        return Err(ApiError::bad_request(
            "`names` must not contain empty names",
        ));
    }
    let generated: GeneratedSorterConfig = match &req.config {
        Some(draft) => {
            validate(ConfigKey::Sorter, draft).map_err(issues_to_error)?;
            effective_config(Some(&serde_json::to_vec(draft).unwrap_or_default()))
                .map_err(|e| ApiError::Unprocessable(e.to_string(), Vec::new()))?
        }
        None => {
            // Stored sorter configuration; without NATS the defaults apply.
            let stored = match state.config_store.get(GeneratedSorterConfig::KEY).await {
                Ok(e) => e.map(|e| e.value),
                Err(StoreError::Unavailable(_)) => None,
                Err(e) => return Err(store_err(e)),
            };
            effective_config(stored.as_deref())
                .map_err(|e| ApiError::Internal(format!("stored sorter configuration: {e}")))?
        }
    };
    let cfg = SorterConfig::from(&generated);
    let match_cfg = MatchConfig::from(&generated);
    let known: Vec<Artist> = state
        .readers
        .read(|conn| {
            let mut out = Vec::new();
            for a in artists::list(conn)? {
                let aliases = artists::aliases(conn, a.id)?;
                out.push(Artist::new(a.name).with_aliases(aliases));
            }
            Ok(out)
        })
        .await?;
    let index = ArtistIndex::new(&known, match_cfg);
    let results: Vec<Value> = req
        .names
        .iter()
        .map(|name| {
            let outcome = analyze(NameInput::new(name), &cfg, &index);
            sort_result(name, &outcome, &cfg, &known, match_cfg)
        })
        .collect();
    Ok(Json(json!({ "results": results })))
}

fn sort_result(
    name: &str,
    outcome: &Outcome,
    cfg: &SorterConfig,
    known: &[Artist],
    match_cfg: MatchConfig,
) -> Value {
    let target_path = outcome.target_path(cfg);
    match outcome {
        Outcome::Sorted {
            group,
            artist,
            title,
            rule,
            new_artist,
        } => {
            let matched_alias = if *new_artist || matches!(rule, Rule::ParentFolder | Rule::Manual)
            {
                None
            } else {
                matched_alias(name, artist, known, match_cfg)
            };
            json!({
                "name": name,
                "rule": rule.as_str(),
                "artist": artist,
                "artist_is_new": new_artist,
                "matched_alias": matched_alias,
                "title": title,
                "group": group,
                "target_path": target_path,
            })
        }
        Outcome::Unorganized { name: title } => json!({
            "name": name,
            "rule": "unorganized",
            "artist": null,
            "artist_is_new": false,
            "matched_alias": null,
            "title": title,
            "group": null,
            "target_path": target_path,
        }),
    }
}

/// The alias (longest) of `artist` that starts the file name, if the name does not start with
/// the artist's main name. Aliases are the stored comparison keys.
fn matched_alias(
    file_name: &str,
    artist: &str,
    known: &[Artist],
    match_cfg: MatchConfig,
) -> Option<String> {
    let folded_name = fold(file_name, match_cfg);
    if folded_name.starts_with(&fold(artist, match_cfg)) {
        return None;
    }
    known
        .iter()
        .filter(|a| a.name == artist)
        .flat_map(|a| a.aliases.iter())
        .filter(|alias| folded_name.starts_with(&fold(alias, match_cfg)))
        .max_by_key(|alias| alias.len())
        .cloned()
}
