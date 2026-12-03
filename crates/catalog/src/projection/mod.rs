//! Projektion des Event-Logs auf die Fachtabellen (Design-Doc 8, 10).
//!
//! [`apply`] speichert ein Event unverändert in `events` und projiziert es in derselben
//! Transaktion auf `videos`, `vpdq_frames` und `rejects`. `duplicates` füllt `duplicates` und `duplicate_exceptions`; `sorting`, `artists` und
//! `trash` füllen `sort_info`, `artists`, `artist_aliases` und `trash`.

mod artists;
pub mod consumer;
mod duplicates;
pub mod encode_state;
mod handlers;
pub mod rebuild;
mod sorting;
pub mod stall;
pub mod state;
mod trash;

use rusqlite::Connection;
use serde_json::Value;
use vp_common::generated::Envelope;

use crate::db::DbError;
use crate::db::events::{self, EventRecord};
use crate::db::videos::{self, VideoStatus};
use crate::live::events::VideoShort;
use crate::naming::Naming;
use encode_state::{EncodeTransition, encode_transition};
use state::{Transition, transition};

#[derive(Debug, thiserror::Error)]
pub enum ProjectionError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// Ergebnis von [`apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Stored,
    /// Die Event-ID war schon vorhanden: nichts wurde geändert.
    Duplicate,
}

/// Zeitstempel im Format aller Zeitspalten.
pub(crate) fn time_of(env: &Envelope) -> String {
    env.time
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Umschlag → Zeile für `events`.
pub fn record_from(env: &Envelope) -> Result<EventRecord, ProjectionError> {
    Ok(EventRecord {
        id: (*env.id).clone(),
        r#type: (*env.type_).clone(),
        version: env.version.get() as i64,
        source: (*env.source).clone(),
        time: time_of(env),
        subject: env.subject.as_ref().map(|s| s.to_string()),
        correlation_id: env.correlation_id.as_ref().map(|c| (**c).clone()),
        causation_id: env.causation_id.as_ref().map(|c| (**c).clone()),
        data: serde_json::to_string(&env.data)?,
    })
}

/// Umgekehrt: gespeicherte Zeile → Umschlag (für den Neuaufbau).
pub fn envelope_from(rec: &EventRecord) -> Result<Envelope, ProjectionError> {
    let data: Value = serde_json::from_str(&rec.data)?;
    let v = serde_json::json!({
        "id": rec.id, "type": rec.r#type, "version": rec.version, "source": rec.source,
        "time": rec.time, "subject": rec.subject, "correlation_id": rec.correlation_id,
        "causation_id": rec.causation_id, "data": data,
    });
    let mut v = v;
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
    }
    Ok(serde_json::from_value(v)?)
}

/// Speichert das Event und projiziert es. Idempotent über die Event-ID. `naming` liefert die
/// Sorter-Regeln für Alias-Schlüssel.
pub fn apply(tx: &Connection, env: &Envelope, naming: &Naming) -> Result<Outcome, ProjectionError> {
    if !events::insert(tx, &record_from(env)?)? {
        return Ok(Outcome::Duplicate);
    }
    project(tx, env, naming)?;
    Ok(Outcome::Stored)
}

/// Like [`apply`], but also describes the affected video (status before/after) for the live
/// stream. Returns the `video` projection only when the event refers to a known video.
pub fn apply_described(
    tx: &Connection,
    env: &Envelope,
    naming: &Naming,
) -> Result<(Outcome, Option<VideoShort>), ProjectionError> {
    let ulid = env
        .data
        .get("video_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let before = match &ulid {
        Some(u) => videos::get_by_correlation(tx, u)?.map(|v| (v.status, v.encode_status)),
        None => None,
    };
    let outcome = apply(tx, env, naming)?;
    if outcome == Outcome::Duplicate {
        return Ok((outcome, None));
    }
    let video = match &ulid {
        Some(u) => videos::get_by_correlation(tx, u)?.map(|v| VideoShort {
            id: v.id,
            status: v.status.as_str().to_owned(),
            status_changed: before.map(|b| b.0) != Some(v.status),
            encode_status: v.encode_status.as_str().to_owned(),
            encode_status_changed: before.map(|b| b.1) != Some(v.encode_status),
        }),
        None => None,
    };
    Ok((outcome, video))
}

/// Projiziert ein bereits gespeichertes Event. Fehler im Payload oder im Ablauf (unbekanntes
/// Video, ungültiger Übergang) werden protokolliert und verhindern nichts; nur Datenbankfehler
/// werden gemeldet.
pub fn project(tx: &Connection, env: &Envelope, naming: &Naming) -> Result<(), ProjectionError> {
    let ty = env.type_.as_str();
    let data = Value::Object(env.data.clone());
    let video = match data.get("video_id").and_then(Value::as_str) {
        Some(id) => videos::get_by_correlation(tx, id)?,
        None => None,
    };
    let from = video.as_ref().map(|v| v.status);
    let tr = transition(ty, &data, from);
    let ctx = handlers::Ctx {
        tx,
        env,
        data: &data,
        video: video.as_ref(),
        at: time_of(env),
        naming,
    };
    match tr {
        Transition::Invalid { from, to } => {
            tracing::warn!(event = %*env.id, r#type = ty, ?from, %to, "invalid state transition");
            ctx.invalid_transition(from, to)?;
            return Ok(());
        }
        Transition::Keep | Transition::To(_) => {}
    }
    let applied = handlers::dispatch(&ctx)?;
    if let (true, Transition::To(status)) = (applied, tr)
        && let Some(v) = ctx.current()?
        && from != Some(status)
    {
        videos::set_status(tx, v.id, status, &ctx.at, Some(&env.id))?;
    }
    if applied {
        project_encode_status(&ctx, video.as_ref())?;
    }
    duplicates::project(&ctx)?;
    sorting::project(&ctx)?;
    Ok(())
}

/// Runs the `encode_status` machine for the event (after the field projection, so that the
/// decision uses the state *before* the event).
fn project_encode_status(
    ctx: &handlers::Ctx<'_>,
    before: Option<&videos::Video>,
) -> Result<(), ProjectionError> {
    let Some(v) = before else {
        return Ok(());
    };
    let ty = ctx.env.type_.as_str();
    let tr = encode_transition(
        ty,
        ctx.data,
        v.status,
        v.encode_status,
        v.encode.encode_profile.is_some(),
    );
    match tr {
        EncodeTransition::Keep => {}
        EncodeTransition::To(status, detail) => {
            videos::set_encode_status(
                ctx.tx,
                v.id,
                status,
                detail.as_deref(),
                &ctx.at,
                Some(&ctx.env.id),
            )?;
        }
        EncodeTransition::Invalid { from, to } => {
            tracing::warn!(event = %*ctx.env.id, r#type = ty, %from, %to, "invalid encode_status transition");
            ctx.invalid_encode_transition(from, to)?;
        }
    }
    Ok(())
}

pub(crate) fn status_name(s: Option<VideoStatus>) -> Value {
    s.map_or(Value::Null, |s| Value::String(s.to_string()))
}
