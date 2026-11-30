//! Table `config_revisions`: history of the configuration written through the settings API.
//!
//! `revision` is the KV revision of the bucket `vp-config`. The current value lives in the KV;
//! this table keeps every revision this catalog wrote, with user and comment (the KV history
//! is capped and carries neither).

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigRevision {
    pub key: String,
    pub revision: u64,
    /// JSON text of the stored overlay (not merged with defaults).
    pub value: String,
    pub updated_at: String,
    pub updated_by: Option<String>,
    pub comment: Option<String>,
    /// `put` | `restore`
    pub operation: String,
    pub restored_from: Option<u64>,
}

const COLUMNS: &str =
    "key, revision, value, updated_at, updated_by, comment, operation, restored_from";

fn map_row(r: &Row<'_>) -> rusqlite::Result<ConfigRevision> {
    Ok(ConfigRevision {
        key: r.get(0)?,
        revision: u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
        value: r.get(2)?,
        updated_at: r.get(3)?,
        updated_by: r.get(4)?,
        comment: r.get(5)?,
        operation: r.get(6)?,
        restored_from: r
            .get::<_, Option<i64>>(7)?
            .and_then(|n| u64::try_from(n).ok()),
    })
}

/// Stores a revision. Idempotent per `(key, revision)`; returns whether a row was added.
pub fn insert(conn: &Connection, r: &ConfigRevision) -> Result<bool> {
    let n = conn.execute(
        &format!(
            "INSERT INTO config_revisions ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT(key, revision) DO NOTHING"
        ),
        params![
            r.key,
            i64::try_from(r.revision).unwrap_or(i64::MAX),
            r.value,
            r.updated_at,
            r.updated_by,
            r.comment,
            r.operation,
            r.restored_from.and_then(|n| i64::try_from(n).ok())
        ],
    )?;
    Ok(n == 1)
}

pub fn get(conn: &Connection, key: &str, revision: u64) -> Result<Option<ConfigRevision>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM config_revisions WHERE key = ?1 AND revision = ?2"),
            params![key, i64::try_from(revision).unwrap_or(i64::MAX)],
            map_row,
        )
        .optional()?)
}

/// Newest first; returns the page and the total number of revisions of `key`.
pub fn list(
    conn: &Connection,
    key: &str,
    offset: u64,
    limit: u32,
) -> Result<(Vec<ConfigRevision>, u64)> {
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM config_revisions WHERE key = ?1",
        [key],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM config_revisions WHERE key = ?1 ORDER BY revision DESC LIMIT ?2 OFFSET ?3"
    ))?;
    let rows = stmt
        .query_map(
            params![key, limit, i64::try_from(offset).unwrap_or(i64::MAX)],
            map_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((rows, u64::try_from(total).unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    fn rev(key: &str, revision: u64) -> ConfigRevision {
        ConfigRevision {
            key: key.into(),
            revision,
            value: "{}".into(),
            updated_at: "2026-01-01T00:00:00.123Z".into(),
            updated_by: Some("admin".into()),
            comment: None,
            operation: "put".into(),
            restored_from: None,
        }
    }

    #[test]
    fn insert_get_list_newest_first() {
        let conn = testutil::conn();
        for n in [3, 7, 9] {
            assert!(insert(&conn, &rev("sorter", n)).unwrap());
        }
        assert!(insert(&conn, &rev("encoder", 5)).unwrap());
        assert!(!insert(&conn, &rev("sorter", 7)).unwrap(), "idempotent");
        assert_eq!(get(&conn, "sorter", 7).unwrap().unwrap().revision, 7);
        assert!(get(&conn, "sorter", 8).unwrap().is_none());
        let (page, total) = list(&conn, "sorter", 0, 2).unwrap();
        assert_eq!(total, 3);
        assert_eq!(page.iter().map(|r| r.revision).collect::<Vec<_>>(), [9, 7]);
        let (page, _) = list(&conn, "sorter", 2, 2).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].revision, 3);
    }

    #[test]
    fn operation_is_constrained() {
        let conn = testutil::conn();
        let mut r = rev("sorter", 1);
        r.operation = "other".into();
        assert!(insert(&conn, &r).is_err());
    }
}
