//! Projektion der Papierkorb-Events auf `trash` (Design-Doc 7.4). Einträge werden über die
//! ULID des Sorters (`trash_id`) gefunden.

use vp_common::generated::{TrashAddedV1, TrashKind, TrashPurgedV1, TrashRestoredV1};

use super::ProjectionError;
use super::handlers::Ctx;
use crate::db::rejects::{self, RejectResolution};
use crate::db::trash::{self, NewTrashEntry};
use crate::db::videos;

pub(super) fn project(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    match c.env.type_.as_str() {
        "trash.added" => added(c),
        "trash.restored" => {
            let Some(p) = c.parse::<TrashRestoredV1>() else {
                return Ok(());
            };
            finish(c, &p.trash_id, Some(p.path.as_str()))
        }
        "trash.purged" => {
            let Some(p) = c.parse::<TrashPurgedV1>() else {
                return Ok(());
            };
            finish(c, &p.trash_id, None)
        }
        _ => Ok(()),
    }
}

fn added(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<TrashAddedV1>() else {
        return Ok(());
    };
    if trash::get_by_ulid(c.tx, &p.trash_id)?.is_some() {
        return Ok(());
    }
    let video_id = match &p.video_id {
        Some(v) => {
            let found = videos::get_by_correlation(c.tx, v)?.map(|v| v.id);
            if found.is_none() {
                tracing::warn!(event = %*c.env.id, video = %***v, "unknown video; trash entry without video");
            }
            found
        }
        None => None,
    };
    let id = trash::insert(
        c.tx,
        &NewTrashEntry {
            video_id,
            path: p.path.to_string(),
            kind: p.kind.to_string(),
            size_bytes: i64::try_from(p.size_bytes).unwrap_or(i64::MAX),
            added_at: c.at.clone(),
        },
    )?;
    trash::set_ulid(c.tx, id, &p.trash_id)?;
    if p.kind == TrashKind::Reject
        && let Some(video) = video_id
    {
        let n = rejects::resolve_open_by_path(
            c.tx,
            video,
            p.original_path.as_str(),
            RejectResolution::Deleted,
        )?;
        if n == 0 {
            tracing::warn!(event = %*c.env.id, path = %p.original_path.as_str(), "no open reject for trashed file");
        }
    }
    Ok(())
}

/// `restored_to`: Ort nach dem Wiederherstellen; `None` = endgültig gelöscht.
fn finish(c: &Ctx<'_>, ulid: &str, restored_to: Option<&str>) -> Result<(), ProjectionError> {
    let Some(e) = trash::get_by_ulid(c.tx, ulid)? else {
        tracing::warn!(event = %*c.env.id, trash_id = ulid, "unknown trash entry");
        return Ok(());
    };
    match restored_to {
        Some(to) => {
            let first = e.in_trash();
            trash::mark_restored(c.tx, e.id, &c.at)?;
            // Only the first delivery reopens; a later re-trash must not be undone by a replay.
            if first
                && e.kind == "reject"
                && let Some(video) = e.video_id
            {
                rejects::reopen_deleted_for_video(c.tx, video, to)?;
            }
        }
        None => {
            trash::mark_purged(c.tx, e.id, &c.at)?;
        }
    }
    Ok(())
}
