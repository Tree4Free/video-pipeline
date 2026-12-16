//! Command-Endpunkte (`x-nats-command`): prüfen den Zustand im Catalog, veröffentlichen genau
//! ein Command und antworten `202 CommandAccepted`. Die Wirkung erscheint später als Event.
//!
//! IDs der API sind INTEGER, Events tragen ULIDs: Videos über `videos.correlation_id`,
//! Papierkorb-Einträge über `trash.trash_ulid`.

use std::collections::BTreeMap;
use std::str::FromStr;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::post;
use chrono::SecondsFormat;
use rusqlite::Connection;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use vp_common::generated::{
    ArtistAliasAddedV1, ArtistImportV1, ArtistImportV1ArtistsItem, ArtistName, ArtistPrerunV1,
    DuplicateResolution, DuplicateResolveV1, EncodeProfile, JobCancelV1, JobRetryV1,
    JobRetryV1Reason, JobStage, LogicalPath, MatchKey, RejectTrashV1, ServiceName, ServicePauseV1,
    ServicePauseV1Instance, ServiceResumeV1, ServiceResumeV1Instance, SortAssignV1,
    SortAssignV1Title, TrashPurgeV1, TrashRestoreV1, Ulid, UserName, VideoId,
};
use vp_common::message::Message;
use vp_common::nats::EventContext;
use vp_common::runtime::is_pausable;

use super::AppState;
use super::artists::{clean_name, match_key, publish_and_apply};
use super::commands::{Accepted, CommandAccepted, CommandContext, idempotent, send};
use super::error::ApiError;
use crate::db::duplicates::{self, DuplicateStatus};
use crate::db::rejects::{self, RejectFilter};
use crate::db::videos::{self, EncodeStatus, VideoStatus};
use crate::db::{PageRequest, artists, events, sort_info, trash};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/services/{instance}/pause", post(pause_service))
        .route("/services/{instance}/resume", post(resume_service))
        .route("/videos/{video_id}/jobs/retry", post(retry_video_job))
        .route("/videos/{video_id}/jobs/cancel", post(cancel_video_job))
        .route(
            "/duplicates/{duplicate_id}/resolve",
            post(resolve_duplicate),
        )
        .route("/rejects/{reject_id}/retry", post(retry_reject))
        .route("/rejects/{reject_id}/trash", post(trash_reject))
        .route("/unsorted/suggestions/confirm", post(confirm_suggestions))
        .route("/unsorted/{video_id}/assign", post(assign_unsorted))
        .route("/artists/prerun", post(start_prerun))
        .route("/artists/import", post(import_artists))
        .route("/trash/{trash_id}/restore", post(restore_trash))
        .route("/trash/{trash_id}/purge", post(purge_trash_entry))
        .route("/trash/purge", post(purge_trash_all))
}

// ───────────────────────────── Hilfen ─────────────────────────────

/// Nicht numerische IDs gibt es nicht → `404`.
pub(super) fn parse_id(s: &str) -> Result<i64, ApiError> {
    s.parse().map_err(|_| ApiError::NotFound)
}

/// Pflicht-Body; ungültiges JSON, fehlende oder unbekannte Felder → `400`.
pub(super) fn body<T: DeserializeOwned>(b: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(b).map_err(|e| ApiError::bad_request(format!("invalid body: {e}")))
}

/// Optionaler Body: leer = Standardwerte.
fn opt_body<T: DeserializeOwned + Default>(b: &Bytes) -> Result<T, ApiError> {
    if b.iter().all(u8::is_ascii_whitespace) {
        Ok(T::default())
    } else {
        body(b)
    }
}

pub(super) fn user(ctx: &CommandContext) -> Result<UserName, ApiError> {
    UserName::try_from(ctx.requested_by.as_str())
        .map_err(|e| ApiError::Internal(format!("user name not valid for commands: {e}")))
}

pub(super) fn video_id(correlation_id: &str) -> Result<VideoId, ApiError> {
    Ulid::try_from(correlation_id)
        .map(VideoId)
        .map_err(|e| ApiError::Internal(format!("video {correlation_id}: {e}")))
}

fn artist_name(name: &str) -> Result<ArtistName, ApiError> {
    ArtistName::try_from(name).map_err(|e| ApiError::bad_request(format!("artist name: {e}")))
}

fn conflict<T>(msg: impl Into<String>) -> Result<T, ApiError> {
    Err(ApiError::Conflict(msg.into()))
}

pub(super) fn video_ctx(vid: &VideoId) -> EventContext {
    EventContext::for_video(vid)
}

/// Stufe, die bei einem Wiederholen ausgelöst wird. `None` = keine Wiederholung möglich.
/// `last_reject` ist `(service, reason_code)` des letzten offenen Rejects (nur bei `REJECTED`).
/// Library videos (`STORED`/`UNORGANIZED`) can retry a failed or orphaned encode
/// (`encode_status` `FAILED`/`ENCODING`); everything else about their encoding goes through
/// `POST /videos/encode`.
pub fn stage_for(
    status: VideoStatus,
    encode_status: EncodeStatus,
    last_reject: Option<(&str, &str)>,
) -> Option<JobStage> {
    use VideoStatus::*;
    match status {
        Stored | Unorganized => {
            matches!(encode_status, EncodeStatus::Failed | EncodeStatus::Encoding)
                .then_some(JobStage::Encode)
        }
        Discovered => Some(JobStage::Ingest),
        Ingested => Some(JobStage::Probe),
        Probed | HashQueued => Some(JobStage::Hash),
        Hashed => Some(JobStage::Match),
        EncodeQueued | Encoding => Some(JobStage::Encode),
        Verified => Some(JobStage::Sort),
        Rejected => last_reject.and_then(|(service, reason)| stage_for_service(service, reason)),
        // Duplikate werden entschieden, Endzustände nicht wiederholt.
        // SORT_QUEUED has no retry (the sorter owns the pending job); stalled ones show up as
        // `stalled` in the UI.
        Duplicate | SortQueued | Discarded | Replaced => None,
    }
}

/// Stufe, in der ein Service Rejects erzeugt. Ein Analyzer-Reject mit `ENCODE_FAILED` meldet ein
/// dauerhaft abgelehntes `job.retry(encode)`/`duplicate.resolve` (#248): wiederholbar als Encode.
fn stage_for_service(service: &str, reason_code: &str) -> Option<JobStage> {
    match service {
        "analyzer" if reason_code == "ENCODE_FAILED" => Some(JobStage::Encode),
        // A hash retry whose file was gone is reported by the analyzer (#427).
        "analyzer" if reason_code == "HASH_FAILED" => Some(JobStage::Hash),
        "analyzer" => Some(JobStage::Probe),
        "hash-worker" => Some(JobStage::Hash),
        "matcher" => Some(JobStage::Match),
        "encoder" => Some(JobStage::Encode),
        "sorter" => Some(JobStage::Sort),
        _ => None,
    }
}

pub(super) fn load_video(conn: &Connection, id: i64) -> Result<videos::Video, ApiError> {
    videos::get(conn, id)?.ok_or(ApiError::NotFound)
}

// ───────────────────────────── Services ─────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReasonBody {
    reason: Option<String>,
}

/// `<service>@<host>` → Dienst und volle Instanzkennung; sonst `404`.
fn parse_instance(instance: &str) -> Result<(ServiceName, &str), ApiError> {
    let (service, host) = instance.split_once('@').ok_or(ApiError::NotFound)?;
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ApiError::NotFound);
    }
    let service = ServiceName::from_str(service).map_err(|_| ApiError::NotFound)?;
    Ok((service, instance))
}

async fn pause_service(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(instance): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("pause:{instance}"), || async {
        let (service, inst) = parse_instance(&instance)?;
        if !is_pausable(service) {
            return conflict(format!("service `{service}` cannot be paused"));
        }
        let ReasonBody { reason } = opt_body(&b)?;
        let cmd = ServicePauseV1 {
            service,
            instance: Some(ServicePauseV1Instance::try_from(inst).map_err(|_| ApiError::NotFound)?),
            reason,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, EventContext::origin()).await?.into())
    })
    .await
}

async fn resume_service(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(instance): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("resume:{instance}"), || async {
        let (service, inst) = parse_instance(&instance)?;
        if !is_pausable(service) {
            return conflict(format!("service `{service}` cannot be paused"));
        }
        let ReasonBody { reason } = opt_body(&b)?;
        let cmd = ServiceResumeV1 {
            service,
            instance: Some(
                ServiceResumeV1Instance::try_from(inst).map_err(|_| ApiError::NotFound)?,
            ),
            reason,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, EventContext::origin()).await?.into())
    })
    .await
}

// ───────────────────────────── Jobs ─────────────────────────────

/// Body of `POST /videos/{id}/jobs/retry`; both fields are passed through to `vp.job.retry`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobRetryRequest {
    profile: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

fn check_reason(reason: &Option<String>) -> Result<(), ApiError> {
    match reason {
        Some(r) if r.chars().count() > 500 => Err(ApiError::bad_request("`reason` too long")),
        _ => Ok(()),
    }
}

async fn retry_video_job(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("retry-video:{id}"), || async {
        let id = parse_id(&id)?;
        let req: JobRetryRequest = opt_body(&b)?;
        check_reason(&req.reason)?;
        let (corr, stage, orphan_probe) = state
            .readers
            .read(move |conn| {
                Ok((|| {
                    let v = load_video(conn, id)?;
                    // For ENCODING videos the orphan check needs the last event time.
                    let probe = if v.status == VideoStatus::Encoding
                        || v.encode_status == EncodeStatus::Encoding
                    {
                        crate::db::stalled::last_event_at(conn, id)?
                    } else {
                        None
                    };
                    let reject = if v.status == VideoStatus::Rejected {
                        latest_open_reject(conn, id)?
                    } else {
                        None
                    };
                    match stage_for(
                        v.status,
                        v.encode_status,
                        reject.as_ref().map(|(s, r)| (s.as_str(), r.as_str())),
                    ) {
                        Some(stage) => Ok((v.correlation_id, stage, probe)),
                        None => conflict(format!("video in state {} cannot be retried", v.status)),
                    }
                })())
            })
            .await??;
        let profile = match req.profile.as_deref() {
            None => None,
            Some(p) => {
                let profile = EncodeProfile::from_str(p)
                    .map_err(|_| ApiError::bad_request("`profile` is not a valid profile name"))?;
                if stage != JobStage::Encode {
                    return Err(ApiError::bad_request("profile only valid for stage encode"));
                }
                Some(profile)
            }
        };
        let reason = req
            .reason
            .as_deref()
            .map(JobRetryV1Reason::from_str)
            .transpose()
            .map_err(|_| ApiError::bad_request("`reason` too long"))?;
        let vid = video_id(&corr)?;
        // An ENCODING video without recent event or progress has lost its encoder: tell the
        // analyzer to re-queue it although the encode is "running" (#269).
        let orphaned = stage == JobStage::Encode
            && orphan_probe
                .as_deref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .is_some_and(|last| {
                    crate::watchdog::is_orphaned(
                        std::time::SystemTime::now(),
                        last.with_timezone(&chrono::Utc),
                        state.progress.last_seen(&corr),
                        state.started_at.elapsed(),
                        std::time::Duration::from_secs(
                            state.stuck_policy.get().watchdog.encoding_liveness_s.max(0) as u64,
                        ),
                    )
                });
        let cmd = JobRetryV1 {
            orphaned,
            video_id: vid.clone(),
            stage,
            requested_by: user(&ctx)?,
            profile,
            reason,
        };
        Ok(send(&state, cmd, video_ctx(&vid)).await?.into())
    })
    .await
}

/// `(service, reason_code)` of the newest open reject.
fn latest_open_reject(
    conn: &Connection,
    video_id: i64,
) -> Result<Option<(String, String)>, ApiError> {
    let page = rejects::list(
        conn,
        &RejectFilter {
            resolved: rejects::ResolvedFilter::Open,
            video_id: Some(video_id),
            ..Default::default()
        },
        PageRequest::new(1, 0),
    )?;
    Ok(page
        .items
        .into_iter()
        .next()
        .map(|r| (r.service, r.reason_code)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobCancelRequest {
    reason: Option<String>,
}

async fn cancel_video_job(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("cancel-video:{id}"), || async {
        let id = parse_id(&id)?;
        let req: JobCancelRequest = opt_body(&b)?;
        check_reason(&req.reason)?;
        let corr = state
            .readers
            .read(move |conn| {
                Ok((|| {
                    let v = load_video(conn, id)?;
                    let library_job =
                        matches!(v.status, VideoStatus::Stored | VideoStatus::Unorganized)
                            && matches!(
                                v.encode_status,
                                EncodeStatus::Queued | EncodeStatus::Encoding
                            );
                    match v.status {
                        VideoStatus::EncodeQueued | VideoStatus::Encoding => Ok(v.correlation_id),
                        _ if library_job => Ok(v.correlation_id),
                        s => conflict(format!("no cancellable job in state {s}")),
                    }
                })())
            })
            .await??;
        if let Some(reason) = &req.reason {
            tracing::info!(video = id, %reason, "cancel reason is not part of vp.job.cancel");
        }
        let vid = video_id(&corr)?;
        let cmd = JobCancelV1 {
            video_id: vid.clone(),
            stage: JobStage::Encode,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, video_ctx(&vid)).await?.into())
    })
    .await
}

// ───────────────────────────── Duplikate ─────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DuplicateResolveRequest {
    action: DuplicateResolution,
    #[serde(default)]
    note: Option<String>,
}

async fn resolve_duplicate(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("resolve-duplicate:{id}"), || async {
        let id = parse_id(&id)?;
        let req: DuplicateResolveRequest = body(&b)?;
        if req.note.as_ref().is_some_and(|n| n.chars().count() > 500) {
            return Err(ApiError::bad_request("`note` too long"));
        }
        let (new, existing) = state
            .readers
            .read(move |conn| {
                Ok((|| {
                    let d = duplicates::get(conn, id)?.ok_or(ApiError::NotFound)?;
                    if d.status != DuplicateStatus::Open {
                        return conflict(format!("duplicate case is {}", d.status));
                    }
                    Ok((
                        load_video(conn, d.video_id)?.correlation_id,
                        load_video(conn, d.existing_id)?.correlation_id,
                    ))
                })())
            })
            .await??;
        let vid = video_id(&new)?;
        let cmd = DuplicateResolveV1 {
            video_id: vid.clone(),
            existing_video_id: video_id(&existing)?,
            action: req.action,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, video_ctx(&vid)).await?.into())
    })
    .await
}

// ───────────────────────────── Rejects ─────────────────────────────

async fn retry_reject(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("retry-reject:{id}"), || async {
        let id = parse_id(&id)?;
        let (corr, stage) = state
            .readers
            .read(move |conn| {
                Ok((|| {
                    let r = rejects::get(conn, id)?.ok_or(ApiError::NotFound)?;
                    if let Some(done) = &r.resolved {
                        return conflict(format!("reject already handled ({done})"));
                    }
                    let Some(video) = r.video_id else {
                        return conflict("reject has no video to retry");
                    };
                    let Some(stage) = stage_for_service(&r.service, &r.reason_code) else {
                        return conflict(format!("no retry for service {}", r.service));
                    };
                    Ok((load_video(conn, video)?.correlation_id, stage))
                })())
            })
            .await??;
        let vid = video_id(&corr)?;
        let cmd = JobRetryV1 {
            orphaned: false,
            video_id: vid.clone(),
            stage,
            requested_by: user(&ctx)?,
            profile: None,
            reason: None,
        };
        Ok(send(&state, cmd, video_ctx(&vid)).await?.into())
    })
    .await
}

/// `vp.reject.trash`: Reject in den Papierkorb. Rejects ohne Video (nie ingestiert) bleiben
/// unter `rejected/`, weil das Command eine Video-ID verlangt.
async fn trash_reject(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("trash-reject:{id}"), || async {
        let id = parse_id(&id)?;
        let (corr, path) = state
            .readers
            .read(move |conn| {
                Ok((|| {
                    let r = rejects::get(conn, id)?.ok_or(ApiError::NotFound)?;
                    if let Some(done) = &r.resolved {
                        return conflict(format!("reject already handled ({done})"));
                    }
                    let Some(video) = r.video_id else {
                        return conflict("reject has no video to move to the trash");
                    };
                    Ok((load_video(conn, video)?.correlation_id, r.file_path))
                })())
            })
            .await??;
        let vid = video_id(&corr)?;
        let path = LogicalPath::try_from(path.as_str())
            .map_err(|e| ApiError::Internal(format!("reject path not valid for commands: {e}")))?;
        let cmd = RejectTrashV1 {
            video_id: vid.clone(),
            path,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, video_ctx(&vid)).await?.into())
    })
    .await
}

// ───────────────────────────── Sortierung ─────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SortAssignRequest {
    artist_id: Option<i64>,
    artist_name: Option<String>,
    /// `true`: file the video without an artist (`no_artist_dir`).
    #[serde(default)]
    no_artist: bool,
    title: String,
    #[serde(default)]
    strict_name: bool,
}

fn title(t: &str) -> Result<SortAssignV1Title, ApiError> {
    SortAssignV1Title::try_from(t).map_err(|e| ApiError::bad_request(format!("title: {e}")))
}

async fn assign_unsorted(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("assign:{id}"), || async {
        let id = parse_id(&id)?;
        let req: SortAssignRequest = body(&b)?;
        let mut new_title = title(&req.title)?;
        let strict = req.strict_name;
        let who = match (req.artist_id, &req.artist_name, req.no_artist) {
            (Some(_), None, false) | (None, Some(_), false) | (None, None, true) => {
                (req.artist_id, req.artist_name.clone())
            }
            _ => {
                return Err(ApiError::bad_request(
                    "exactly one of `artist_id`, `artist_name` and `no_artist: true` is required",
                ));
            }
        };
        let (corr, name, stored_path) = state
            .readers
            .read(move |conn| {
                Ok((|| {
                    let v = load_video(conn, id)?;
                    // `None`: without an artist (`no_artist: true`).
                    let name = match who {
                        (Some(a), _) => {
                            Some(artists::get(conn, a)?.ok_or(ApiError::NotFound)?.name)
                        }
                        (None, n) => n,
                    };
                    if v.status != VideoStatus::Unorganized {
                        return conflict(format!("video is {}, not UNORGANIZED", v.status));
                    }
                    Ok((v.correlation_id, name, v.stored_path))
                })())
            })
            .await??;
        if strict {
            let (_, _, ext) = stored_path
                .as_deref()
                .and_then(super::rename::split_stored)
                .ok_or_else(|| {
                    ApiError::conflict_code("not_in_library", "video has no stored file")
                })?;
            new_title = title(&super::rename::check_title(&req.title, ext)?)?;
        }
        let vid = video_id(&corr)?;
        let cmd = SortAssignV1 {
            video_id: vid.clone(),
            artist: name.as_deref().map(artist_name).transpose()?,
            title: Some(new_title),
            strict_name: strict,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, video_ctx(&vid)).await?.into())
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SuggestionConfirmRequest {
    video_ids: Option<Vec<i64>>,
    artist_id: Option<i64>,
}

/// Ein `vp.sort.assign` je Video mit Vorschlag; Videos ohne Vorschlag werden übersprungen.
async fn confirm_suggestions(
    State(state): State<AppState>,
    ctx: CommandContext,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, "confirm-suggestions", || async {
        let req: SuggestionConfirmRequest = body(&b)?;
        let ids = match (req.video_ids, req.artist_id) {
            (Some(ids), None) if !ids.is_empty() => Some(ids),
            (None, Some(_)) => None,
            _ => {
                return Err(ApiError::bad_request(
                    "exactly one of `video_ids` (non-empty) and `artist_id` is required",
                ));
            }
        };
        let artist = req.artist_id;
        // (correlation_id, Künstlername, abgeleiteter Titel)
        let plan = state
            .readers
            .read(move |conn| {
                Ok((|| {
                    let video_ids = match (ids, artist) {
                        (Some(ids), _) => ids,
                        (None, Some(a)) => {
                            artists::get(conn, a)?.ok_or(ApiError::NotFound)?;
                            sort_info::video_ids_suggesting(conn, a)?
                        }
                        (None, None) => Vec::new(),
                    };
                    let mut plan = Vec::new();
                    for vid in video_ids {
                        let Some(info) = sort_info::get(conn, vid)? else {
                            continue;
                        };
                        let Some(a) = info.suggested_artist_id else {
                            continue;
                        };
                        let Some(v) = videos::get(conn, vid)? else {
                            continue;
                        };
                        if v.status != VideoStatus::Unorganized {
                            continue;
                        }
                        let name = artists::get(conn, a)?.ok_or(ApiError::NotFound)?.name;
                        plan.push((v.correlation_id, name, info.title));
                    }
                    Ok::<_, ApiError>(plan)
                })())
            })
            .await??;
        let who = user(&ctx)?;
        let mut items: Vec<CommandAccepted> = Vec::new();
        for (corr, name, derived_title) in plan {
            let vid = video_id(&corr)?;
            let cmd = SortAssignV1 {
                video_id: vid.clone(),
                artist: Some(artist_name(&name)?),
                title: SortAssignV1Title::try_from(derived_title.as_str()).ok(),
                strict_name: false,
                requested_by: who.clone(),
            };
            items.push(send(&state, cmd, video_ctx(&vid)).await?);
        }
        Ok(Accepted(serde_json::json!({ "items": items })))
    })
    .await
}

// ───────────────────────────── Künstler ─────────────────────────────

async fn start_prerun(
    State(state): State<AppState>,
    ctx: CommandContext,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, "prerun", || async {
        if state.readers.read(events::artist_prerun_running).await? {
            return conflict("an artist prerun is already running");
        }
        let cmd = ArtistPrerunV1 {
            path: None,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, EventContext::origin()).await?.into())
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtistImportRequest {
    artists: Vec<ImportCandidate>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportCandidate {
    name: String,
    alias_of: Option<i64>,
}

async fn import_artists(
    State(state): State<AppState>,
    ctx: CommandContext,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, "import-artists", || async {
        let req: ArtistImportRequest = body(&b)?;
        if req.artists.is_empty() {
            return Err(ApiError::bad_request("`artists` must not be empty"));
        }
        let wanted = req.artists;
        let naming = state.naming.get();
        // Name des Bestandskünstlers je `alias_of`.
        let targets: BTreeMap<i64, String> = {
            let ids: Vec<i64> = wanted.iter().filter_map(|c| c.alias_of).collect();
            state
                .readers
                .read(move |conn| {
                    let mut m = BTreeMap::new();
                    for id in ids {
                        if let Some(a) = artists::get(conn, id)? {
                            m.insert(id, a.name);
                        }
                    }
                    Ok(m)
                })
                .await?
        };
        // Neue Künstler (mit Aliassen) gehen in das Command. Aliasse eines **Bestandskünstlers**
        // veröffentlicht der Catalog selbst als `vp.artist.alias_added`: Der Sorter darf dieses
        // Event nicht senden (Producer laut `schemas/catalog.json` nur `catalog`).
        let mut order: Vec<String> = Vec::new();
        let mut aliases: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut existing: Vec<(i64, ArtistName, MatchKey)> = Vec::new();
        for c in wanted {
            artist_name(&c.name)?;
            let Some(id) = c.alias_of else {
                if !aliases.contains_key(&c.name) {
                    order.push(c.name.clone());
                }
                aliases.entry(c.name).or_default();
                continue;
            };
            if !targets.contains_key(&id) {
                return Err(ApiError::bad_request(format!("unknown `alias_of` {id}")));
            }
            let alias = clean_name(&c.name, "alias")?;
            let key = match_key(&naming, &alias)?;
            if !existing.iter().any(|(i, _, k)| *i == id && *k == key) {
                existing.push((id, alias, key));
            }
        }
        // Prüfen, bevor etwas veröffentlicht wird: Alias schon vorhanden → überspringen,
        // Kollision mit einem anderen Künstler → 409.
        let checked = {
            let keys: Vec<(i64, String)> = existing
                .iter()
                .map(|(i, _, k)| (*i, k.to_string()))
                .collect();
            state
                .readers
                .read(move |conn| {
                    let mut out = Vec::new();
                    for (id, key) in keys {
                        let own = artists::aliases(conn, id)?.contains(&key);
                        let clash = match artists::find_by_key(conn, &key)? {
                            Some(o) if !own && (o.id != id || o.match_key == key) => Some(o.name),
                            _ => None,
                        };
                        out.push((own, clash));
                    }
                    Ok(out)
                })
                .await?
        };
        let mut new_aliases = Vec::new();
        for ((id, alias, key), (own, clash)) in existing.into_iter().zip(checked) {
            if let Some(other) = clash {
                return conflict(format!("alias `{}` collides with artist `{other}`", *alias));
            }
            if !own {
                new_aliases.push((id, alias, key));
            }
        }
        let mut items = Vec::new();
        for name in order {
            items.push(ArtistImportV1ArtistsItem {
                name: artist_name(&name)?,
                aliases: None,
            });
        }
        let who = user(&ctx)?;
        let mut accepted: Option<CommandAccepted> = None;
        if !items.is_empty() {
            let cmd = ArtistImportV1 {
                artists: items,
                requested_by: who.clone(),
            };
            accepted = Some(send(&state, cmd, EventContext::origin()).await?);
        }
        for (id, alias, key) in new_aliases {
            let artist = artist_name(&targets[&id])?;
            let payload = ArtistAliasAddedV1 {
                alias,
                alias_key: key,
                artist_name: artist,
            };
            let env = publish_and_apply(&state, payload, &who).await?;
            accepted.get_or_insert_with(|| CommandAccepted {
                command_id: env.id.to_string(),
                subject: ArtistAliasAddedV1::SUBJECT.to_owned(),
                accepted_at: env.time.to_rfc3339_opts(SecondsFormat::Millis, true),
                correlation_id: env.correlation_id.as_ref().map(|c| c.to_string()),
            });
        }
        match accepted {
            Some(a) => Ok(a.into()),
            None => conflict("nothing to import: all aliases already exist"),
        }
    })
    .await
}

// ───────────────────────────── Papierkorb ─────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeConfirm {
    confirm: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeAllConfirm {
    confirm: bool,
    expected_count: u64,
}

/// ULID des Eintrags, wenn er noch im Papierkorb liegt und schon projiziert ist.
fn trash_ulid(conn: &Connection, id: i64) -> Result<Ulid, ApiError> {
    let entry = trash::get(conn, id)?.ok_or(ApiError::NotFound)?;
    if !entry.in_trash() {
        return conflict("trash entry is already purged or restored");
    }
    let ulid = trash::get_ulid(conn, id)?
        .ok_or_else(|| ApiError::Conflict("trash entry not projected yet".into()))?;
    Ulid::try_from(ulid.as_str()).map_err(|e| ApiError::Internal(format!("trash {id}: {e}")))
}

async fn restore_trash(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("restore-trash:{id}"), || async {
        let id = parse_id(&id)?;
        let ulid = state
            .readers
            .read(move |conn| Ok(trash_ulid(conn, id)))
            .await??;
        let cmd = TrashRestoreV1 {
            trash_id: ulid,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, EventContext::origin()).await?.into())
    })
    .await
}

async fn purge_trash_entry(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("purge-trash:{id}"), || async {
        let id = parse_id(&id)?;
        let req: PurgeConfirm = body(&b)?;
        if !req.confirm {
            return Err(ApiError::bad_request("`confirm` must be true"));
        }
        let ulid = state
            .readers
            .read(move |conn| Ok(trash_ulid(conn, id)))
            .await??;
        let cmd = TrashPurgeV1 {
            all: None,
            trash_ids: Some(vec![ulid]),
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, EventContext::origin()).await?.into())
    })
    .await
}

async fn purge_trash_all(
    State(state): State<AppState>,
    ctx: CommandContext,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, "purge-trash-all", || async {
        let req: PurgeAllConfirm = body(&b)?;
        if !req.confirm {
            return Err(ApiError::bad_request("`confirm` must be true"));
        }
        let (count, _) = state.readers.read(trash::totals).await?;
        if count != req.expected_count {
            return conflict(format!(
                "trash holds {count} entries, expected {}",
                req.expected_count
            ));
        }
        let cmd = TrashPurgeV1 {
            all: Some(serde_json::Value::Bool(true)),
            trash_ids: None,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, EventContext::origin()).await?.into())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_for_status_table() {
        use VideoStatus::*;
        let cases = [
            (Discovered, None, Some(JobStage::Ingest)),
            (Ingested, None, Some(JobStage::Probe)),
            (Probed, None, Some(JobStage::Hash)),
            (HashQueued, None, Some(JobStage::Hash)),
            (Hashed, None, Some(JobStage::Match)),
            (EncodeQueued, None, Some(JobStage::Encode)),
            (Encoding, None, Some(JobStage::Encode)),
            (Verified, None, Some(JobStage::Sort)),
            (
                Rejected,
                Some(("encoder", "ENCODE_FAILED")),
                Some(JobStage::Encode),
            ),
            (
                Rejected,
                Some(("analyzer", "PROBE_FAILED")),
                Some(JobStage::Probe),
            ),
            (
                Rejected,
                Some(("analyzer", "ENCODE_FAILED")),
                Some(JobStage::Encode),
            ),
            (
                Rejected,
                Some(("analyzer", "HASH_FAILED")),
                Some(JobStage::Hash),
            ),
            (
                Rejected,
                Some(("hash-worker", "HASH_FAILED")),
                Some(JobStage::Hash),
            ),
            (Rejected, Some(("catalog", "ENCODE_FAILED")), None),
            (Rejected, None, None),
            (Duplicate, None, None),
            (Stored, None, None),
            (Unorganized, None, None),
            (SortQueued, None, None),
            (Discarded, None, None),
            (Replaced, None, None),
        ];
        for (status, service, want) in cases {
            assert_eq!(
                stage_for(status, EncodeStatus::NotEncoded, service),
                want,
                "{status} / {service:?}"
            );
        }
    }

    #[test]
    fn stage_for_library_videos_depends_on_encode_status() {
        for status in [VideoStatus::Stored, VideoStatus::Unorganized] {
            for enc in EncodeStatus::ALL {
                let want = matches!(enc, EncodeStatus::Failed | EncodeStatus::Encoding)
                    .then_some(JobStage::Encode);
                assert_eq!(stage_for(status, enc, None), want, "{status} / {enc}");
            }
        }
        // Other video states ignore the encode status.
        assert_eq!(
            stage_for(VideoStatus::SortQueued, EncodeStatus::Failed, None),
            None
        );
    }

    #[test]
    fn opt_body_empty_is_default() {
        let r: JobCancelRequest = opt_body(&Bytes::new()).unwrap();
        assert!(r.reason.is_none());
        assert!(opt_body::<JobCancelRequest>(&Bytes::from_static(b"{\"x\":1}")).is_err());
    }
}
