//! Data that extensions attach to videos and artists.
//!
//! Every extension owns one JSON object per entity. Readers get them combined into one object
//! keyed by extension id; they are stored as separate rows, so two extensions can write to the
//! same entity at the same time without overwriting each other, and lookups by a value (for
//! example the id in the external system) stay inside one extension.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};
use vp_core::VideoId;
use vp_core::ids::ArtistId;

use crate::{DbError, time};

/// What the data is attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Entity {
    Video(VideoId),
    Artist(ArtistId),
}

/// Kind of an [`Entity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityKind {
    Video,
    Artist,
}

impl EntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntityKind::Video => "video",
            EntityKind::Artist => "artist",
        }
    }

    /// Data table and its id column.
    fn table(self) -> (&'static str, &'static str) {
        match self {
            EntityKind::Video => ("video_external_data", "video_id"),
            EntityKind::Artist => ("artist_external_data", "artist_id"),
        }
    }
}

impl Entity {
    pub fn kind(self) -> EntityKind {
        match self {
            Entity::Video(_) => EntityKind::Video,
            Entity::Artist(_) => EntityKind::Artist,
        }
    }

    fn id(self) -> i64 {
        match self {
            Entity::Video(id) => id.0,
            Entity::Artist(id) => id.0,
        }
    }
}

/// All external data of an entity, keyed by extension id.
pub fn all(conn: &Connection, entity: Entity) -> Result<Map<String, Value>, DbError> {
    let (table, column) = entity.kind().table();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT extension_id, data FROM {table} WHERE {column} = ?1 ORDER BY extension_id"
    ))?;
    let rows = stmt.query_map([entity.id()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Map::new();
    for row in rows {
        let (extension, data) = row?;
        out.insert(extension, serde_json::from_str(&data)?);
    }
    Ok(out)
}

/// The data one extension stored on an entity.
pub fn get(
    conn: &Connection,
    entity: Entity,
    extension_id: &str,
) -> Result<Option<Value>, DbError> {
    let (table, column) = entity.kind().table();
    let raw: Option<String> = conn
        .query_row(
            &format!("SELECT data FROM {table} WHERE {column} = ?1 AND extension_id = ?2"),
            params![entity.id(), extension_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.map(|r| serde_json::from_str(&r)).transpose()?)
}

/// Replaces the data of one extension on an entity. Fails if the entity does not exist.
pub fn set(
    conn: &Connection,
    entity: Entity,
    extension_id: &str,
    data: &Map<String, Value>,
) -> Result<(), DbError> {
    let (table, column) = entity.kind().table();
    let kind = entity.kind().as_str();
    let exists: bool = conn.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM {kind}s WHERE id = ?1)"),
        [entity.id()],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(DbError::NotFound(format!("{kind} {}", entity.id())));
    }
    conn.execute(
        &format!(
            "INSERT INTO {table} ({column}, extension_id, data, updated_at) \
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT ({column}, extension_id) \
             DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at"
        ),
        params![
            entity.id(),
            extension_id,
            serde_json::to_string(data)?,
            time::now()
        ],
    )?;
    Ok(())
}

/// Removes the data of one extension from an entity. Idempotent.
pub fn remove(conn: &Connection, entity: Entity, extension_id: &str) -> Result<(), DbError> {
    let (table, column) = entity.kind().table();
    conn.execute(
        &format!("DELETE FROM {table} WHERE {column} = ?1 AND extension_id = ?2"),
        params![entity.id(), extension_id],
    )?;
    Ok(())
}

/// Ids of the entities on which `extension_id` stored `value` under the top-level `key`,
/// oldest first.
pub fn find(
    conn: &Connection,
    kind: EntityKind,
    extension_id: &str,
    key: &str,
    value: &Value,
) -> Result<Vec<i64>, DbError> {
    if key.contains('"') {
        return Err(DbError::Conflict(format!("invalid key {key:?}")));
    }
    let value: rusqlite::types::Value = match value {
        Value::String(s) => s.clone().into(),
        Value::Bool(b) => i64::from(*b).into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().unwrap_or_default().into(),
        },
        _ => {
            return Err(DbError::Conflict(
                "only strings, numbers and booleans can be searched".into(),
            ));
        }
    };
    let (table, column) = kind.table();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {column} FROM {table} WHERE extension_id = ?1 AND json_extract(data, ?2) = ?3 \
         ORDER BY {column}"
    ))?;
    let rows = stmt.query_map(params![extension_id, format!("$.\"{key}\""), value], |r| {
        r.get(0)
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Copies the data of a merged artist to its new artist where that has none of the extension.
pub(crate) fn move_artist_data(
    conn: &Connection,
    from: ArtistId,
    into: ArtistId,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT OR IGNORE INTO artist_external_data (artist_id, extension_id, data, updated_at) \
         SELECT ?2, extension_id, data, updated_at FROM artist_external_data WHERE artist_id = ?1",
        params![from.0, into.0],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Db, artists};
    use serde_json::json;

    fn object(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn extensions_have_separate_data_that_can_be_searched() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let (id, _) = artists::find_or_create(c, "Lena")?;
            let lena = Entity::Artist(id);
            set(c, lena, "a", &object(json!({"remote_id": "x1", "n": 3})))?;
            set(c, lena, "b", &object(json!({"remote_id": "x2"})))?;
            set(c, lena, "a", &object(json!({"remote_id": "x3", "n": 3})))?;
            assert_eq!(
                Value::Object(all(c, lena)?),
                json!({"a": {"remote_id": "x3", "n": 3}, "b": {"remote_id": "x2"}})
            );
            let hits = |ext, key, v| find(c, EntityKind::Artist, ext, key, &v);
            assert_eq!(hits("a", "remote_id", json!("x3"))?, [id.0]);
            assert_eq!(hits("a", "n", json!(3))?, [id.0]);
            assert!(hits("b", "remote_id", json!("x3"))?.is_empty());
            remove(c, lena, "b")?;
            assert_eq!(get(c, lena, "b")?, None);
            assert!(matches!(
                set(c, Entity::Video(VideoId(9)), "a", &Map::new()),
                Err(DbError::NotFound(_))
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn data_follows_a_merge_and_goes_away_with_the_artist() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let (from, _) = artists::find_or_create(c, "Lena M.")?;
            let (into, _) = artists::find_or_create(c, "Lena Muster")?;
            set(c, Entity::Artist(from), "a", &object(json!({"v": 1})))?;
            set(c, Entity::Artist(from), "b", &object(json!({"v": 1})))?;
            set(c, Entity::Artist(into), "a", &object(json!({"v": 2})))?;
            artists::merge(c, from, into)?;
            assert_eq!(
                Value::Object(all(c, Entity::Artist(into))?),
                json!({"a": {"v": 2}, "b": {"v": 1}})
            );
            artists::delete(c, into)?;
            let left: i64 = c.query_row("SELECT COUNT(*) FROM artist_external_data", [], |r| {
                r.get(0)
            })?;
            assert_eq!(left, 0);
            Ok(())
        })
        .unwrap();
    }
}
