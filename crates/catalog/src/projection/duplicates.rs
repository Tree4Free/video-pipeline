//! Projection of the duplicate events onto `duplicates` and `duplicate_exceptions` (issue #91,
//! design doc 5.5–5.8, 8.2, 10).
//!
//! * `video.duplicate_detected` opens a case (idempotent via `find_open`).
//! * `duplicate.resolve` (a command, see the state machine in `state.rs`) closes the open case;
//!   `not_duplicate` additionally records the pair in `duplicate_exceptions`. `defer` changes
//!   nothing. The status of `videos` is set by the state machine, not here.
//! * `match.completed` has no table of its own: `duplicates` has no column for the candidate
//!   list. Its values are kept in the stored event and reach the table via `duplicate_detected`.
//! * `video.unique` only changes `videos.status` (state machine: `HASHED` → `ENCODE_QUEUED`, #245). It follows a `match.completed`
//!   without candidates, so there should be no open case. If there is one anyway (e.g. after
//!   re-hashing) it stays open and is logged: closing it would pre-empt a user decision.
//!
//! All timestamps come from the event (`Ctx::at`), never from the system clock, so that a
//! rebuild yields identical tables.

use serde_json::json;
use vp_common::generated::{DuplicateResolution, DuplicateResolveV1, VideoDuplicateDetectedV1};

use super::ProjectionError;
use super::handlers::Ctx;
use crate::db::duplicates::{self as db, DuplicateStatus, NewDuplicate};
use crate::db::videos::{self, Video};

pub(super) fn project(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    match c.env.type_.as_str() {
        "video.duplicate_detected" => detected(c),
        "duplicate.resolve" => resolve(c),
        "video.unique" => unique(c),
        // "match.completed": no table, see module docs.
        _ => Ok(()),
    }
}

/// Resolves a video by its ULID; warns if unknown.
fn lookup(c: &Ctx<'_>, ulid: &str, role: &str) -> Result<Option<Video>, ProjectionError> {
    let v = videos::get_by_correlation(c.tx, ulid)?;
    if v.is_none() {
        tracing::warn!(event = %*c.env.id, r#type = %*c.env.type_, video = ulid, role,
            "unknown video; duplicate projection skipped");
    }
    Ok(v)
}

fn detected(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<VideoDuplicateDetectedV1>() else {
        return Ok(());
    };
    let new = lookup(c, &p.video_id, "new")?;
    let existing = lookup(c, &p.existing_video_id, "existing")?;
    if let (Some(new), None) = (&new, &existing) {
        c.push_warning_once(
            new.id,
            json!({
                "kind": "unknown_existing_video",
                "type": "video.duplicate_detected",
                "existing_video_id": p.existing_video_id.to_string(),
            }),
        )?;
    }
    let (Some(new), Some(existing)) = (new, existing) else {
        return Ok(());
    };
    if db::find_open(c.tx, new.id, existing.id)?.is_some() {
        return Ok(());
    }
    db::insert(
        c.tx,
        &NewDuplicate {
            video_id: new.id,
            existing_id: existing.id,
            match_type: p.match_type.to_string(),
            query_match_pct: Some(*p.query_match_pct),
            target_match_pct: Some(*p.target_match_pct),
            new_is_better: Some(p.comparison.new_is_better),
            comparison: Some(serde_json::to_string(&p.comparison)?),
            thresholds: Some(serde_json::to_string(&p.thresholds)?),
        },
    )?;
    Ok(())
}

fn resolve(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<DuplicateResolveV1>() else {
        return Ok(());
    };
    let status = match p.action {
        DuplicateResolution::Replace => DuplicateStatus::Replaced,
        DuplicateResolution::Discard => DuplicateStatus::Discarded,
        DuplicateResolution::NotDuplicate => DuplicateStatus::NotDuplicate,
        DuplicateResolution::Defer => return Ok(()),
    };
    let new = lookup(c, &p.video_id, "new")?;
    let existing = lookup(c, &p.existing_video_id, "existing")?;
    let (Some(new), Some(existing)) = (new, existing) else {
        return Ok(());
    };
    let Some(case) = db::find_open(c.tx, new.id, existing.id)? else {
        tracing::warn!(event = %*c.env.id, video = %p.video_id, "no open duplicate case to resolve");
        return Ok(());
    };
    db::resolve(c.tx, case.id, status, &p.requested_by, &c.at)?;
    if status == DuplicateStatus::NotDuplicate {
        db::add_exception(c.tx, new.id, existing.id)?;
    }
    Ok(())
}

fn unique(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(v) = c.video else {
        return Ok(());
    };
    if db::for_video(c.tx, v.id)?
        .iter()
        .any(|d| d.video_id == v.id && d.status == DuplicateStatus::Open)
    {
        tracing::warn!(event = %*c.env.id, video = v.id, "video.unique with an open duplicate case; left open");
    }
    Ok(())
}
