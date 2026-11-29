//! Projektion der Künstler-Events auf `artists` und `artist_aliases` (Design-Doc 7.3).

use vp_common::generated::{
    ArtistAddedV1, ArtistAliasAddedV1, ArtistAliasRemovedV1, ArtistMergedV1, ArtistRemovedV1,
    ArtistRenamedV1,
};

use super::ProjectionError;
use super::handlers::Ctx;
use crate::db::artists::{self, NewArtist};

pub(super) fn project(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    match c.env.type_.as_str() {
        "artist.added" => added(c),
        "artist.renamed" => renamed(c),
        "artist.merged" => merged(c),
        "artist.removed" => removed(c),
        "artist.alias_added" => alias_added(c),
        "artist.alias_removed" => alias_removed(c),
        // prerun_completed und die Commands werden nur gespeichert.
        _ => Ok(()),
    }
}

fn added(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<ArtistAddedV1>() else {
        return Ok(());
    };
    let artist = match artists::get_by_name(c.tx, &p.name)? {
        Some(a) => a,
        None => {
            if let Some(other) = artists::find_by_key(c.tx, &p.match_key)? {
                tracing::warn!(event = %*c.env.id, name = %*p.name, existing = %other.name,
                    "match_key already taken; artist not added");
                return Ok(());
            }
            let id = artists::insert(
                c.tx,
                &NewArtist {
                    name: p.name.to_string(),
                    match_key: p.match_key.to_string(),
                    source: p.source.to_string(),
                    created_at: c.at.clone(),
                },
            )?;
            match artists::get(c.tx, id)? {
                Some(a) => a,
                None => return Ok(()),
            }
        }
    };
    for alias in p.aliases.iter().flatten() {
        let key = c.naming.fold(alias);
        match artists::find_by_key(c.tx, &key)? {
            Some(o) if o.id != artist.id => {
                tracing::warn!(event = %*c.env.id, alias = %**alias, owner = %o.name, "alias belongs to another artist");
            }
            _ => artists::add_alias(c.tx, &key, artist.id)?,
        }
    }
    Ok(())
}

fn renamed(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<ArtistRenamedV1>() else {
        return Ok(());
    };
    let Some(artist) = artists::get_by_name(c.tx, &p.old_name)? else {
        if artists::get_by_name(c.tx, &p.new_name)?.is_none() {
            tracing::warn!(event = %*c.env.id, old = %*p.old_name, "unknown artist; rename ignored");
        }
        return Ok(());
    };
    if let Some(o) = artists::get_by_name(c.tx, &p.new_name)?
        && o.id != artist.id
    {
        tracing::warn!(event = %*c.env.id, new = %*p.new_name, "new name already taken; rename ignored");
        return Ok(());
    }
    if let Some(o) = artists::find_by_key(c.tx, &p.match_key)?
        && o.id != artist.id
    {
        tracing::warn!(event = %*c.env.id, key = %*p.match_key, "match_key taken; rename ignored");
        return Ok(());
    }
    let old_key = artist.match_key.clone();
    artists::rename(c.tx, artist.id, &p.new_name, &p.match_key)?;
    if old_key != *p.match_key {
        if p.keep_old_name_as_alias {
            // Old spelling stays findable (design doc 7.3).
            artists::add_alias(c.tx, &old_key, artist.id)?;
        } else {
            // Drop the old key if an earlier event left it as this artist's alias.
            artists::remove_alias(c.tx, &old_key)?;
        }
    }
    Ok(())
}

fn merged(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<ArtistMergedV1>() else {
        return Ok(());
    };
    let Some(target) = artists::get_by_name(c.tx, &p.target_name)? else {
        tracing::warn!(event = %*c.env.id, target = %*p.target_name, "unknown merge target");
        return Ok(());
    };
    for name in &p.source_names {
        match artists::get_by_name(c.tx, name)? {
            Some(src) => {
                artists::merge(c.tx, src.id, target.id)?;
            }
            None => tracing::debug!(source = %**name, "merge source already gone"),
        }
    }
    Ok(())
}

fn removed(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<ArtistRemovedV1>() else {
        return Ok(());
    };
    let Some(artist) = artists::get_by_name(c.tx, &p.name)? else {
        tracing::debug!(name = %*p.name, "artist already gone");
        return Ok(());
    };
    // Re-check: a video may have been assigned since the API checked.
    if artists::video_count(c.tx, artist.id)? > 0 {
        tracing::warn!(event = %*c.env.id, name = %*p.name, "artist still has videos; removal ignored");
        return Ok(());
    }
    artists::delete(c.tx, artist.id)?;
    Ok(())
}

fn alias_added(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<ArtistAliasAddedV1>() else {
        return Ok(());
    };
    let Some(artist) = artists::get_by_name(c.tx, &p.artist_name)? else {
        tracing::warn!(event = %*c.env.id, artist = %*p.artist_name, "unknown artist; alias ignored");
        return Ok(());
    };
    match artists::find_by_key(c.tx, &p.alias_key)? {
        Some(o) if o.id != artist.id => {
            tracing::warn!(event = %*c.env.id, alias = %*p.alias_key, owner = %o.name, "key belongs to another artist; alias ignored");
        }
        Some(o) if o.match_key == *p.alias_key => {
            tracing::debug!(alias = %*p.alias_key, "alias equals the artist's own key; ignored");
        }
        _ => artists::add_alias(c.tx, &p.alias_key, artist.id)?,
    }
    Ok(())
}

fn alias_removed(c: &Ctx<'_>) -> Result<(), ProjectionError> {
    let Some(p) = c.parse::<ArtistAliasRemovedV1>() else {
        return Ok(());
    };
    let Some(artist) = artists::get_by_name(c.tx, &p.artist_name)? else {
        tracing::debug!(artist = %*p.artist_name, "artist gone; alias removal ignored");
        return Ok(());
    };
    // Only drop the alias if it still belongs to this artist.
    if artists::aliases(c.tx, artist.id)?
        .iter()
        .any(|k| *k == *p.alias_key)
    {
        artists::remove_alias(c.tx, &p.alias_key)?;
    }
    Ok(())
}
