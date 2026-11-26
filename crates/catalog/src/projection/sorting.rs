//! Projektion von Sortier-Events auf `sort_info`; delegiert Künstler und Papierkorb (Issue #92).
//!
//! `stored_path` und `replaced_by` setzt schon `handlers::sort_completed`; `sort.failed` hat keine
//! Fachtabelle (der Status kommt aus der Zustandsmaschine).

use serde_json::json;
use vp_common::generated::{SortCompletedV1, SortSuggestedV1, SortUnorganizedV1};

use super::handlers::Ctx;
use super::{ProjectionError, artists, trash};
use crate::db::artists as db_artists;
use crate::db::sort_info::{self, SortInfo};

pub(super) fn project(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    match c.env.type_.as_str() {
        "sort.completed" => completed(c),
        "sort.unorganized" => unorganized(c),
        "sort.suggested" => suggested(c),
        t if t.starts_with("artist.") => artists::project(c),
        t if t.starts_with("trash.") => trash::project(c),
        _ => Ok(()),
    }
}

fn completed(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<SortCompletedV1>()) else {
        return Ok(());
    };
    let artist = db_artists::get_by_name(c.tx, &p.artist)?;
    if artist.is_none() {
        tracing::warn!(event = %*c.env.id, artist = %*p.artist, "unknown artist; sort_info without artist");
        c.push_warning_once(
            v.id,
            json!({"kind": "unknown_artist", "type": "sort.completed", "artist": p.artist.to_string()}),
        )?;
    }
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
