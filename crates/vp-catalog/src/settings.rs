//! Runtime settings edited in the web UI, stored as JSON per key.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{DbError, time};

/// Reads a setting; `None` if it was never saved.
pub fn get<T: DeserializeOwned>(conn: &Connection, key: &str) -> Result<Option<T>, DbError> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(raw.map(|r| serde_json::from_str(&r)).transpose()?)
}

/// Reads a setting or its default.
pub fn get_or_default<T: DeserializeOwned + Default>(
    conn: &Connection,
    key: &str,
) -> Result<T, DbError> {
    Ok(get(conn, key)?.unwrap_or_default())
}

/// Saves a setting.
pub fn set<T: Serialize>(conn: &Connection, key: &str, value: &T) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![key, serde_json::to_string(value)?, time::now()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    #[derive(Debug, Default, PartialEq, Serialize, serde::Deserialize)]
    struct Thresholds {
        distance: u32,
    }

    #[test]
    fn round_trip() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            assert_eq!(get::<Thresholds>(c, "t")?, None);
            assert_eq!(get_or_default::<Thresholds>(c, "t")?, Thresholds::default());
            set(c, "t", &Thresholds { distance: 31 })?;
            set(c, "t", &Thresholds { distance: 20 })?;
            assert_eq!(get(c, "t")?, Some(Thresholds { distance: 20 }));
            Ok(())
        })
        .unwrap();
    }
}
