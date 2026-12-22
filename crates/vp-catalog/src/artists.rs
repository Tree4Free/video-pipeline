//! Artist list with aliases.
//!
//! Artists and aliases share one namespace of comparison keys ([`vp_core::naming::fold`]):
//! a key maps to exactly one artist, either by its name or by an alias.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use vp_core::VideoId;
use vp_core::ids::ArtistId;
use vp_core::naming::{MatchConfig, fold};

use crate::external_data::{self, Entity};
use crate::videos::{self, Video};
use crate::{DbError, time};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artist {
    pub id: ArtistId,
    pub name: String,
    pub aliases: Vec<String>,
}

/// Comparison key of a name.
pub fn key(name: &str) -> String {
    fold(name.trim(), MatchConfig::default())
}

/// Artist whose name or alias has the same comparison key as `name`.
pub fn resolve(conn: &Connection, name: &str) -> Result<Option<ArtistId>, DbError> {
    let k = key(name);
    Ok(conn
        .query_row(
            "SELECT id FROM artists WHERE fold_key = ?1 \
             UNION ALL SELECT artist_id FROM artist_aliases WHERE fold_key = ?1 LIMIT 1",
            [k],
            |r| r.get(0).map(ArtistId),
        )
        .optional()?)
}

/// Returns the existing artist for `name` (by name or alias) or creates it.
/// The bool is `true` if the artist was created.
pub fn find_or_create(conn: &Connection, name: &str) -> Result<(ArtistId, bool), DbError> {
    if let Some(id) = resolve(conn, name)? {
        return Ok((id, false));
    }
    let name = vp_core::paths::nfc(name.trim());
    if name.is_empty() {
        return Err(DbError::Conflict("artist name is empty".into()));
    }
    conn.execute(
        "INSERT INTO artists (name, fold_key, created_at) VALUES (?1, ?2, ?3)",
        params![name, key(&name), time::now()],
    )?;
    Ok((ArtistId(conn.last_insert_rowid()), true))
}

pub fn get(conn: &Connection, id: ArtistId) -> Result<Artist, DbError> {
    let name: String = conn
        .query_row("SELECT name FROM artists WHERE id = ?1", [id.0], |r| {
            r.get(0)
        })
        .optional()?
        .ok_or_else(|| DbError::NotFound(format!("artist {id}")))?;
    let mut stmt = conn
        .prepare_cached("SELECT alias FROM artist_aliases WHERE artist_id = ?1 ORDER BY alias")?;
    let aliases = stmt
        .query_map([id.0], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(Artist { id, name, aliases })
}

/// All artists with their aliases, sorted by name.
pub fn list(conn: &Connection) -> Result<Vec<Artist>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT a.id, a.name, al.alias FROM artists a \
         LEFT JOIN artist_aliases al ON al.artist_id = a.id \
         ORDER BY a.fold_key, a.id, al.alias",
    )?;
    let mut out: Vec<Artist> = Vec::new();
    let rows = stmt.query_map([], |r| {
        Ok((
            ArtistId(r.get(0)?),
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    for row in rows {
        let (id, name, alias) = row?;
        if out.last().map(|a| a.id) != Some(id) {
            out.push(Artist {
                id,
                name,
                aliases: Vec::new(),
            });
        }
        if let Some(alias) = alias {
            out.last_mut().expect("pushed above").aliases.push(alias);
        }
    }
    Ok(out)
}

/// Adds an alias. Fails if the key already belongs to any artist or alias.
pub fn add_alias(conn: &Connection, id: ArtistId, alias: &str) -> Result<(), DbError> {
    let alias = vp_core::paths::nfc(alias.trim());
    if alias.is_empty() {
        return Err(DbError::Conflict("alias is empty".into()));
    }
    if let Some(owner) = resolve(conn, &alias)? {
        return Err(DbError::Conflict(format!(
            "{alias:?} already belongs to artist {owner}"
        )));
    }
    conn.execute(
        "INSERT INTO artist_aliases (alias, fold_key, artist_id) VALUES (?1, ?2, ?3)",
        params![alias, key(&alias), id.0],
    )?;
    Ok(())
}

/// Renames an artist. The new name must not belong to another artist or alias.
pub fn rename(conn: &Connection, id: ArtistId, name: &str) -> Result<(), DbError> {
    let name = vp_core::paths::nfc(name.trim());
    if name.is_empty() {
        return Err(DbError::Conflict("artist name is empty".into()));
    }
    match resolve(conn, &name)? {
        Some(owner) if owner != id => {
            return Err(DbError::Conflict(format!(
                "{name:?} already belongs to artist {owner}"
            )));
        }
        _ => {}
    }
    // Renaming to one of its own aliases: drop that alias.
    conn.execute(
        "DELETE FROM artist_aliases WHERE artist_id = ?1 AND fold_key = ?2",
        params![id.0, key(&name)],
    )?;
    let changed = conn.execute(
        "UPDATE artists SET name = ?2, fold_key = ?3 WHERE id = ?1",
        params![id.0, name, key(&name)],
    )?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("artist {id}")));
    }
    Ok(())
}

/// Removes an alias of an artist. Idempotent.
pub fn remove_alias(conn: &Connection, id: ArtistId, alias: &str) -> Result<(), DbError> {
    conn.execute(
        "DELETE FROM artist_aliases WHERE artist_id = ?1 AND fold_key = ?2",
        params![id.0, key(alias)],
    )?;
    Ok(())
}

/// Merges `from` into `into`: its videos and aliases move over, its name becomes an alias of
/// `into`, and `from` is deleted. External data moves over for extensions that have none on `into`.
/// Returns the moved video ids, whose files the caller re-files.
pub fn merge(
    conn: &mut Connection,
    from: ArtistId,
    into: ArtistId,
) -> Result<Vec<VideoId>, DbError> {
    let tx = conn.transaction()?;
    let videos = merge_in(&tx, from, into)?;
    tx.commit()?;
    Ok(videos)
}

/// [`merge`] inside a transaction of the caller.
fn merge_in(tx: &Transaction, from: ArtistId, into: ArtistId) -> Result<Vec<VideoId>, DbError> {
    if from == into {
        return Err(DbError::Conflict(
            "cannot merge an artist into itself".into(),
        ));
    }
    let source = get(tx, from)?;
    get(tx, into)?;
    let videos: Vec<VideoId> = {
        let mut stmt = tx.prepare("SELECT id FROM videos WHERE artist_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map([from.0], |r| r.get(0).map(VideoId))?;
        rows.collect::<Result<_, _>>()?
    };
    tx.execute(
        "UPDATE videos SET artist_id = ?2 WHERE artist_id = ?1",
        params![from.0, into.0],
    )?;
    tx.execute(
        "UPDATE videos SET suggested_artist_id = ?2 WHERE suggested_artist_id = ?1",
        params![from.0, into.0],
    )?;
    tx.execute(
        "UPDATE artist_aliases SET artist_id = ?2 WHERE artist_id = ?1",
        params![from.0, into.0],
    )?;
    external_data::move_artist_data(tx, from, into)?;
    tx.execute("DELETE FROM artists WHERE id = ?1", [from.0])?;
    tx.execute(
        "INSERT OR IGNORE INTO artist_aliases (alias, fold_key, artist_id) VALUES (?1, ?2, ?3)",
        params![source.name, key(&source.name), into.0],
    )?;
    Ok(videos)
}

/// An artist that was merged into another one and no longer exists.
#[derive(Debug, Clone, PartialEq)]
pub struct MergedArtist {
    pub id: ArtistId,
    pub name: String,
    /// The external data it had, keyed by extension id.
    pub external: serde_json::Map<String, serde_json::Value>,
}

/// Result of [`merge_many`].
#[derive(Debug, Clone, PartialEq)]
pub struct BulkMerge {
    /// The artist that remains.
    pub id: ArtistId,
    pub name: String,
    /// Its name before the merge.
    pub old_name: String,
    pub merged: Vec<MergedArtist>,
    /// Videos of the merged artists.
    pub moved: Vec<VideoId>,
}

/// Merges several artists into one named `name`, all or nothing. All their previous names become
/// aliases. The artist that has the name already remains, otherwise the one with the most videos.
/// Fails if the name belongs to an artist that is not in `ids`.
pub fn merge_many(
    conn: &mut Connection,
    ids: &[ArtistId],
    name: &str,
) -> Result<BulkMerge, DbError> {
    let name = vp_core::paths::nfc(name.trim());
    if name.is_empty() {
        return Err(DbError::Conflict("artist name is empty".into()));
    }
    let tx = conn.transaction()?;
    let counts = video_counts(&tx)?;
    let mut ids = ids.to_vec();
    ids.sort_by_key(|id| (std::cmp::Reverse(counts.get(id).copied().unwrap_or(0)), *id));
    ids.dedup();
    if ids.len() < 2 {
        return Err(DbError::Conflict(
            "select at least two artists to merge".into(),
        ));
    }
    if let Some(owner) = resolve(&tx, &name)? {
        let Some(i) = ids.iter().position(|id| *id == owner) else {
            let owner = get(&tx, owner)?.name;
            return Err(DbError::Conflict(format!(
                "{name:?} already belongs to {owner:?}; select that artist too or use another name"
            )));
        };
        ids[..=i].rotate_right(1);
    }
    let into = ids[0];
    let old_name = get(&tx, into)?.name;
    let (mut merged, mut moved) = (Vec::new(), Vec::new());
    for &id in &ids[1..] {
        merged.push(MergedArtist {
            id,
            name: get(&tx, id)?.name,
            external: external_data::all(&tx, Entity::Artist(id))?,
        });
        moved.extend(merge_in(&tx, id, into)?);
    }
    rename(&tx, into, &name)?;
    if key(&old_name) != key(&name) {
        add_alias(&tx, into, &old_name)?;
    }
    tx.commit()?;
    Ok(BulkMerge {
        id: into,
        name,
        old_name,
        merged,
        moved,
    })
}

/// Deletes an artist without videos.
pub fn delete(conn: &Connection, id: ArtistId) -> Result<(), DbError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM videos WHERE artist_id = ?1",
        [id.0],
        |r| r.get(0),
    )?;
    if n > 0 {
        return Err(DbError::Conflict(format!(
            "artist {id} still has {n} videos; merge it instead"
        )));
    }
    conn.execute(
        "UPDATE videos SET suggested_artist_id = NULL WHERE suggested_artist_id = ?1",
        [id.0],
    )?;
    let changed = conn.execute("DELETE FROM artists WHERE id = ?1", [id.0])?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("artist {id}")));
    }
    Ok(())
}

/// An artist that is not in the list, suggested by the names of unsorted videos.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistSuggestion {
    /// The spelling of the oldest video.
    pub name: String,
    pub videos: Vec<Video>,
}

/// Open artist suggestions, sorted by name. Spellings with the same comparison key are one
/// suggestion.
pub fn suggestions(conn: &Connection) -> Result<Vec<ArtistSuggestion>, DbError> {
    let mut by_key = std::collections::BTreeMap::<String, ArtistSuggestion>::new();
    for video in videos::with_suggestion(conn)? {
        let Some(name) = video.suggestion.as_ref().map(|s| s.artist.clone()) else {
            continue;
        };
        by_key
            .entry(key(&name))
            .or_insert_with(|| ArtistSuggestion {
                name,
                videos: Vec::new(),
            })
            .videos
            .push(video);
    }
    Ok(by_key.into_values().collect())
}

/// The open suggestion with the comparison key of `name`.
pub fn suggestion(conn: &Connection, name: &str) -> Result<Option<ArtistSuggestion>, DbError> {
    let k = key(name);
    Ok(suggestions(conn)?.into_iter().find(|s| key(&s.name) == k))
}

/// Rejects a suggested artist: its videos stay unsorted, without the suggestion. Returns the
/// number of videos.
pub fn reject_suggestion(conn: &mut Connection, name: &str) -> Result<usize, DbError> {
    let tx = conn.transaction()?;
    let videos = suggestion(&tx, name)?.map(|s| s.videos).unwrap_or_default();
    for video in &videos {
        videos::set_suggestion(&tx, video.id, None)?;
    }
    tx.commit()?;
    Ok(videos.len())
}

/// Number of videos per artist.
pub fn video_counts(
    conn: &Connection,
) -> Result<std::collections::HashMap<ArtistId, i64>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT artist_id, COUNT(*) FROM videos WHERE artist_id IS NOT NULL GROUP BY artist_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((ArtistId(r.get(0)?), r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    #[test]
    fn names_and_aliases_share_one_namespace() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let (lena, created) = find_or_create(c, "Lena Müster")?;
            let (other, _) = find_or_create(c, "Lena M.")?;
            let moved = merge(c, other, lena)?;
            assert!(moved.is_empty());
            assert_eq!(resolve(c, "lena m.")?, Some(lena));
            remove_alias(c, lena, "Lena M.")?;
            assert_eq!(resolve(c, "lena m.")?, None);
            let (gone, _) = find_or_create(c, "Gone")?;
            delete(c, gone)?;
            assert_eq!(resolve(c, "Gone")?, None);
            assert!(created);
            let (again, created) = find_or_create(c, "  lena muster ")?;
            assert_eq!((again, created), (lena, false));

            add_alias(c, lena, "L. Muster")?;
            assert_eq!(resolve(c, "l. muster")?, Some(lena));
            assert!(matches!(
                add_alias(c, lena, "LENA MUSTER"),
                Err(DbError::Conflict(_))
            ));

            let (anna, _) = find_or_create(c, "Anna")?;
            assert!(matches!(
                rename(c, anna, "L. Muster"),
                Err(DbError::Conflict(_))
            ));
            rename(c, lena, "L. Muster")?;
            let a = get(c, lena)?;
            assert_eq!(a.name, "L. Muster");
            assert!(a.aliases.is_empty());

            let all = list(c)?;
            assert_eq!(
                all.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
                ["Anna", "L. Muster"]
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn several_artists_merge_under_a_new_name() {
        use crate::videos::{NewVideo, Origin};
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let mut ids = Vec::new();
            for name in ["Lena M.", "Lena Muster", "Muster, Lena", "Anna"] {
                ids.push(find_or_create(c, name)?.0);
            }
            let (a, b, d, anna) = (ids[0], ids[1], ids[2], ids[3]);
            add_alias(c, d, "LM")?;
            let mut videos = Vec::new();
            for artist in [a, b, b] {
                let new = NewVideo {
                    origin: Origin::Inbox,
                    original_name: "x.mp4".into(),
                    inbox_relpath: None,
                    path: None,
                };
                let id = videos::insert(c, &new)?;
                c.execute(
                    "UPDATE videos SET artist_id = ?2 WHERE id = ?1",
                    params![id.0, artist.0],
                )?;
                videos.push(id);
            }

            // Refused merges change nothing.
            let before = list(c)?;
            let conflict = |r| matches!(r, Err(DbError::Conflict(_)));
            assert!(conflict(merge_many(c, &[a, b], "anna")));
            assert!(conflict(merge_many(c, &[a, a], "New")));
            assert!(conflict(merge_many(c, &[a, b], "  ")));
            assert!(matches!(
                merge_many(c, &[a, b, ArtistId(99)], "New"),
                Err(DbError::NotFound(_))
            ));
            assert_eq!(list(c)?, before);

            // The artist with the most videos remains; every old name becomes an alias.
            let r = merge_many(c, &[a, b, d], " Lena ")?;
            assert_eq!((r.id, r.name.as_str()), (b, "Lena"));
            assert_eq!(r.old_name, "Lena Muster");
            assert_eq!(r.merged.iter().map(|m| m.id).collect::<Vec<_>>(), [a, d]);
            assert_eq!(r.moved, [videos[0]]);
            assert_eq!(video_counts(c)?.get(&b), Some(&3));
            assert_eq!(
                get(c, b)?.aliases,
                ["LM", "Lena M.", "Lena Muster", "Muster, Lena"]
            );

            // An artist that has the name already, here as an alias, remains.
            add_alias(c, anna, "Anna B.")?;
            let r = merge_many(c, &[b, anna], "Anna B.")?;
            assert_eq!((r.id, r.moved.len()), (anna, 3));
            let all = list(c)?;
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].name, "Anna B.");
            assert!(all[0].aliases.contains(&"Anna".to_owned()));
            assert!(!all[0].aliases.contains(&"Anna B.".to_owned()));
            Ok(())
        })
        .unwrap();
    }
}
