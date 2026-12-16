//! Projektion von Sortier-Events auf `sort_info`; delegiert Künstler und Papierkorb (Issue #92).
//!
//! `stored_path` und `replaced_by` setzt schon `handlers::sort_completed`; `sort.failed` hat keine
//! Fachtabelle (der Status kommt aus der Zustandsmaschine).

use serde_json::json;
use vp_common::generated::{LibraryMovedV1, SortCompletedV1, SortSuggestedV1, SortUnorganizedV1};

use super::handlers::Ctx;
use super::{ProjectionError, artists, trash};
use crate::db::DbError;
use crate::db::artists as db_artists;
use crate::db::sort_info::{self, NO_ARTIST_RULE, SortInfo};
use crate::db::videos;

pub(super) fn project(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    match c.env.type_.as_str() {
        "sort.completed" => completed(c),
        "sort.unorganized" => unorganized(c),
        "sort.suggested" => suggested(c),
        "library.moved" => moved(c),
        t if t.starts_with("artist.") => artists::project(c),
        t if t.starts_with("trash.") => trash::project(c),
        _ => Ok(()),
    }
}

fn completed(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<SortCompletedV1>()) else {
        return Ok(());
    };
    // Without `artist` (rule `no_artist`) the video was filed without one on purpose.
    let artist = match &p.artist {
        None => None,
        Some(name) => {
            let artist = db_artists::get_by_name(c.tx, name)?;
            if artist.is_none() {
                tracing::warn!(event = %*c.env.id, artist = %**name, "unknown artist; sort_info without artist");
                c.push_warning_once(
                    v.id,
                    json!({"kind": "unknown_artist", "type": "sort.completed", "artist": name.to_string()}),
                )?;
            }
            artist
        }
    };
    sort_info::upsert(
        c.tx,
        &SortInfo {
            video_id: v.id,
            artist_id: artist.map(|a| a.id),
            title: p.title.to_string(),
            rule: p.rule.to_string(),
            suggested_artist_id: None,
        },
    )?;
    Ok(())
}

fn unorganized(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<SortUnorganizedV1>()) else {
        return Ok(());
    };
    sort_info::upsert(
        c.tx,
        &SortInfo {
            video_id: v.id,
            artist_id: None,
            title: p.title.to_string(),
            rule: "unorganized".into(),
            suggested_artist_id: None,
        },
    )?;
    Ok(())
}

fn suggested(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<SortSuggestedV1>()) else {
        return Ok(());
    };
    let Some(artist) = db_artists::get_by_name(c.tx, &p.artist)? else {
        tracing::warn!(event = %*c.env.id, artist = %*p.artist, "unknown suggested artist");
        return Ok(());
    };
    if !sort_info::set_suggestion(c.tx, v.id, Some(artist.id))? {
        tracing::warn!(event = %*c.env.id, video = v.id, "sort.suggested without sort_info");
    }
    Ok(())
}

/// `library.moved`: der Sorter hat die Datei verschoben; `stored_path` folgt, Status bleibt.
fn moved(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<LibraryMovedV1>()) else {
        return Ok(());
    };
    let current = v.stored_path.as_deref();
    if current != Some(p.to.as_str()) {
        if current != Some(p.from.as_str()) {
            tracing::warn!(event = %*c.env.id, video = v.id, "library.moved: stored_path differs from `from`");
            c.push_warning_once(
                v.id,
                json!({
                    "kind": "path_mismatch",
                    "type": "library.moved",
                    "from": p.from.to_string(),
                    "to": p.to.to_string(),
                    "stored_path": current,
                }),
            )?;
        }
        // The sorter is authoritative for the file location.
        match videos::set_stored(c.tx, v.id, Some(&p.to), v.sha256_stored.as_deref(), &c.at) {
            Ok(_) => {}
            Err(DbError::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                tracing::warn!(event = %*c.env.id, video = v.id, "library.moved: target path already in use");
                c.push_warning_once(
                    v.id,
                    json!({"kind": "path_conflict", "type": "library.moved", "to": p.to.to_string()}),
                )?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    update_sort_info(c, v.id, &p)
}

fn update_sort_info(c: &Ctx<'_>, video_id: i64, p: &LibraryMovedV1) -> Result<(), ProjectionError> {
    if p.artist.is_none() && p.title.is_none() {
        return Ok(());
    }
    let Some(mut info) = sort_info::get(c.tx, video_id)? else {
        tracing::warn!(event = %*c.env.id, video = video_id, "library.moved without sort_info");
        return Ok(());
    };
    if let Some(name) = &p.artist {
        match db_artists::get_by_name(c.tx, name)? {
            Some(a) => {
                info.artist_id = Some(a.id);
                if info.rule == NO_ARTIST_RULE {
                    info.rule = "manual".into();
                }
            }
            None => {
                tracing::warn!(event = %*c.env.id, artist = %**name, "library.moved: unknown artist");
                c.push_warning_once(
                    video_id,
                    json!({"kind": "unknown_artist", "type": "library.moved", "artist": name.to_string()}),
                )?;
            }
        }
    }
    if let Some(title) = &p.title {
        info.title = title.to_string();
    }
    sort_info::upsert(c.tx, &info)?;
    Ok(())
}
