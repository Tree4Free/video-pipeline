//! Registered hash workers (the built-in local worker and remote ones).

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::{DbError, time};

/// Id of the built-in worker that runs inside the server.
pub const LOCAL_WORKER_ID: &str = "local";

/// A registered worker and its dispatch settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HashWorker {
    pub id: String,
    pub name: String,
    pub is_local: bool,
    pub enabled: bool,
    /// 0–100; new jobs go to the free worker with the highest weight.
    pub weight: i64,
    /// Upper bound of parallel jobs for this worker.
    pub max_concurrent: i64,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    /// JSON of the last handshake (versions, capabilities).
    pub info: Option<serde_json::Value>,
}

const COLUMNS: &str =
    "id, name, is_local, enabled, weight, max_concurrent, created_at, last_seen_at, info";

fn from_row(row: &Row<'_>) -> Result<HashWorker, rusqlite::Error> {
    let info: Option<String> = row.get(8)?;
    Ok(HashWorker {
        id: row.get(0)?,
        name: row.get(1)?,
        is_local: row.get(2)?,
        enabled: row.get(3)?,
        weight: row.get(4)?,
        max_concurrent: row.get(5)?,
        created_at: row.get(6)?,
        last_seen_at: row.get(7)?,
        info: info.and_then(|i| serde_json::from_str(&i).ok()),
    })
}

/// Creates the local worker row if it does not exist yet.
pub fn ensure_local(conn: &Connection, default_concurrency: i64) -> Result<HashWorker, DbError> {
    conn.execute(
        "INSERT OR IGNORE INTO hash_workers (id, name, is_local, enabled, weight, max_concurrent, \
         created_at) VALUES (?1, 'Built-in worker', 1, 1, 50, ?2, ?3)",
        params![LOCAL_WORKER_ID, default_concurrency.max(1), time::now()],
    )?;
    get(conn, LOCAL_WORKER_ID)
}

/// Registers a remote worker with the SHA-256 of its token.
pub fn insert_remote(
    conn: &Connection,
    id: &str,
    name: &str,
    token_hash: &str,
    weight: i64,
    max_concurrent: i64,
) -> Result<HashWorker, DbError> {
    if id == LOCAL_WORKER_ID {
        return Err(DbError::Conflict("the id \"local\" is reserved".into()));
    }
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO hash_workers (id, name, token_hash, is_local, enabled, weight, \
         max_concurrent, created_at) VALUES (?1, ?2, ?3, 0, 1, ?4, ?5, ?6)",
        params![
            id,
            name,
            token_hash,
            weight.clamp(0, 100),
            max_concurrent.max(1),
            time::now()
        ],
    )?;
    if inserted == 0 {
        return Err(DbError::Conflict(format!("worker {id:?} already exists")));
    }
    get(conn, id)
}

pub fn get(conn: &Connection, id: &str) -> Result<HashWorker, DbError> {
    find(conn, id)?.ok_or_else(|| DbError::NotFound(format!("worker {id}")))
}

pub fn find(conn: &Connection, id: &str) -> Result<Option<HashWorker>, DbError> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM hash_workers WHERE id = ?1"),
            [id],
            from_row,
        )
        .optional()?)
}

/// Worker that owns the token with this SHA-256.
pub fn find_by_token_hash(
    conn: &Connection,
    token_hash: &str,
) -> Result<Option<HashWorker>, DbError> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM hash_workers WHERE token_hash = ?1 AND is_local = 0"),
            [token_hash],
            from_row,
        )
        .optional()?)
}

/// All workers, local first, then by name.
pub fn list(conn: &Connection) -> Result<Vec<HashWorker>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM hash_workers ORDER BY is_local DESC, name, id"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Changes the dispatch settings; `None` keeps a value.
pub fn update_settings(
    conn: &Connection,
    id: &str,
    enabled: Option<bool>,
    weight: Option<i64>,
    max_concurrent: Option<i64>,
    name: Option<&str>,
) -> Result<HashWorker, DbError> {
    let changed = conn.execute(
        "UPDATE hash_workers SET enabled = COALESCE(?2, enabled), \
         weight = COALESCE(?3, weight), max_concurrent = COALESCE(?4, max_concurrent), \
         name = COALESCE(?5, name) WHERE id = ?1",
        params![
            id,
            enabled,
            weight.map(|w| w.clamp(0, 100)),
            max_concurrent.map(|m| m.max(1)),
            name
        ],
    )?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("worker {id}")));
    }
    get(conn, id)
}

/// Replaces the token of a remote worker.
pub fn set_token_hash(conn: &Connection, id: &str, token_hash: &str) -> Result<(), DbError> {
    let changed = conn.execute(
        "UPDATE hash_workers SET token_hash = ?2 WHERE id = ?1 AND is_local = 0",
        params![id, token_hash],
    )?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("remote worker {id}")));
    }
    Ok(())
}

/// Records the last handshake and the time it was seen.
pub fn touch(conn: &Connection, id: &str, info: Option<&serde_json::Value>) -> Result<(), DbError> {
    conn.execute(
        "UPDATE hash_workers SET last_seen_at = ?2, info = COALESCE(?3, info) WHERE id = ?1",
        params![id, time::now(), info.map(serde_json::Value::to_string)],
    )?;
    Ok(())
}

/// Removes a remote worker. The local worker cannot be removed (disable it instead).
pub fn remove(conn: &Connection, id: &str) -> Result<(), DbError> {
    let changed = conn.execute(
        "DELETE FROM hash_workers WHERE id = ?1 AND is_local = 0",
        [id],
    )?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("remote worker {id}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    #[test]
    fn local_and_remote_workers() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let local = ensure_local(c, 2)?;
            assert!(local.is_local && local.enabled);
            assert_eq!(local.max_concurrent, 2);
            // Idempotent; keeps user changes.
            update_settings(c, LOCAL_WORKER_ID, Some(false), Some(10), None, None)?;
            let local = ensure_local(c, 4)?;
            assert!(!local.enabled);
            assert_eq!((local.weight, local.max_concurrent), (10, 2));

            let mac = insert_remote(c, "macmini", "Mac mini", "h1", 80, 4)?;
            assert_eq!(mac.weight, 80);
            assert!(matches!(
                insert_remote(c, "macmini", "x", "h2", 1, 1),
                Err(DbError::Conflict(_))
            ));
            assert!(matches!(
                insert_remote(c, "local", "x", "h3", 1, 1),
                Err(DbError::Conflict(_))
            ));
            assert_eq!(find_by_token_hash(c, "h1")?.unwrap().id, "macmini");
            set_token_hash(c, "macmini", "h9")?;
            assert!(find_by_token_hash(c, "h1")?.is_none());

            let w = update_settings(c, "macmini", None, Some(500), Some(0), Some("Mac"))?;
            assert_eq!(
                (w.weight, w.max_concurrent, w.name.as_str()),
                (100, 1, "Mac")
            );
            touch(c, "macmini", Some(&serde_json::json!({"v": 1})))?;
            assert!(get(c, "macmini")?.last_seen_at.is_some());

            assert_eq!(list(c)?.first().unwrap().id, LOCAL_WORKER_ID);
            assert!(remove(c, LOCAL_WORKER_ID).is_err());
            remove(c, "macmini")?;
            assert_eq!(list(c)?.len(), 1);
            Ok(())
        })
        .unwrap();
    }
}
