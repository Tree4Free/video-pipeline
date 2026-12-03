//! Versionierte Schema-Migrationen über `PRAGMA user_version`.
//!
//! Migration *n* (1-basiert) steht in `MIGRATIONS[n - 1]`. Jede Migration läuft in einer
//! eigenen Transaktion zusammen mit dem Hochsetzen von `user_version`; bricht sie ab, bleibt
//! die Datenbank auf dem vorherigen Stand. Bereits angewandte Migrationen werden übersprungen,
//! der Aufruf ist also idempotent. Neue Migrationen nur **anhängen**, nie bestehende ändern.

use rusqlite::Connection;

use super::{DbError, Result};

/// Alle Migrationen in Reihenfolge.
pub const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_initial.sql"),
    include_str!("migrations/0002_trash_ulid.sql"),
    include_str!("migrations/0003_config_revisions.sql"),
    include_str!("migrations/0004_src_audio_video_bitrate.sql"),
    include_str!("migrations/0005_status_event_id.sql"),
    include_str!("migrations/0006_encode_status.sql"),
    include_str!("migrations/0007_logs.sql"),
];

/// Schema-Version, die dieses Programm erzeugt.
pub fn latest_version() -> u32 {
    MIGRATIONS.len() as u32
}

/// Aktuelle Schema-Version der Datenbank.
pub fn current_version(conn: &Connection) -> Result<u32> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?)
}

/// Bringt die Datenbank auf den neuesten Stand. Liefert die Anzahl angewandter Migrationen.
pub fn migrate(conn: &mut Connection) -> Result<usize> {
    let current = current_version(conn)?;
    let latest = latest_version();
    if current > latest {
        return Err(DbError::SchemaTooNew {
            found: current,
            supported: latest,
        });
    }
    let mut applied = 0;
    for (idx, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let version = idx as u32 + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(version, "applied catalog db migration");
        applied += 1;
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn
    }

    #[test]
    fn migrates_empty_db() {
        let mut conn = fresh();
        assert_eq!(current_version(&conn).unwrap(), 0);
        assert_eq!(migrate(&mut conn).unwrap(), MIGRATIONS.len());
        assert_eq!(current_version(&conn).unwrap(), latest_version());
    }

    #[test]
    fn migrate_is_idempotent() {
        let mut conn = fresh();
        migrate(&mut conn).unwrap();
        assert_eq!(migrate(&mut conn).unwrap(), 0);
        assert_eq!(migrate(&mut conn).unwrap(), 0);
        assert_eq!(current_version(&conn).unwrap(), latest_version());
    }

    #[test]
    fn migrate_keeps_existing_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate(&mut conn).unwrap();
            conn.execute(
                "INSERT INTO artists (name, match_key, source, created_at) \
                 VALUES ('Foo', 'foo', 'manual', '2026-01-01T00:00:00.000Z')",
                [],
            )
            .unwrap();
        }
        let mut conn = Connection::open(&path).unwrap();
        assert_eq!(migrate(&mut conn).unwrap(), 0);
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM artists", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn migration_4_adds_src_rate_columns_and_keeps_old_rows_null() {
        let mut conn = fresh();
        // Bring the DB to version 3 (the state before #234) and insert a probed row.
        for (idx, sql) in MIGRATIONS.iter().enumerate().take(3) {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", idx as u32 + 1)
                .unwrap();
        }
        conn.execute(
            "INSERT INTO videos (correlation_id, original_name, origin, status, sha256_original, \
             src_bitrate, created_at, updated_at) \
             VALUES ('c1', 'a.mkv', 'manual', 'PROBED', 'x', 1000, \
             '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
        assert_eq!(migrate(&mut conn).unwrap(), MIGRATIONS.len() - 3);
        assert_eq!(current_version(&conn).unwrap(), latest_version());
        let row: (Option<i64>, Option<i64>, Option<i64>, i64) = conn
            .query_row(
                "SELECT src_audio_channels, src_audio_bitrate, src_video_bitrate, src_bitrate \
                 FROM videos",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, (None, None, None, 1000));
    }

    #[test]
    fn rejects_newer_schema() {
        let mut conn = fresh();
        conn.pragma_update(None, "user_version", latest_version() + 1)
            .unwrap();
        let err = migrate(&mut conn).unwrap_err();
        assert!(matches!(err, DbError::SchemaTooNew { .. }), "{err}");
    }

    #[test]
    fn failed_migration_rolls_back() {
        // Simuliert eine teilweise angelegte Tabelle: Migration 1 scheitert an
        // `CREATE TABLE events`, user_version bleibt 0 und nichts sonst wird angelegt.
        let mut conn = fresh();
        conn.execute_batch("CREATE TABLE events (x INTEGER);")
            .unwrap();
        assert!(migrate(&mut conn).is_err());
        assert_eq!(current_version(&conn).unwrap(), 0);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'videos'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }

    type Columns = std::collections::BTreeSet<(String, String, i64, Option<String>, i64)>;

    /// End schema of a connection: table -> columns (order irrelevant) and the index names.
    fn schema_of(
        conn: &Connection,
    ) -> (
        std::collections::BTreeMap<String, Columns>,
        std::collections::BTreeSet<String>,
    ) {
        let names = |kind: &str| -> Vec<String> {
            let mut stmt = conn
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type = ?1 \
                     AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .unwrap();
            stmt.query_map([kind], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let tables = names("table")
            .into_iter()
            .map(|t| {
                let mut stmt = conn
                    .prepare(&format!("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info('{t}')"))
                    .unwrap();
                let cols = stmt
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })
                    .unwrap()
                    .collect::<rusqlite::Result<Columns>>()
                    .unwrap();
                (t, cols)
            })
            .collect();
        (tables, names("index").into_iter().collect())
    }

    #[test]
    fn migration_6_sets_encode_status_from_encode_profile() {
        let mut conn = fresh();
        // Bring the DB to version 5 (the state before #326) and insert rows with and
        // without encode results.
        for (idx, sql) in MIGRATIONS.iter().enumerate().take(5) {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", idx as u32 + 1)
                .unwrap();
        }
        for (corr, status, profile) in [
            ("c1", "STORED", Some("av1-svt-essential")),
            ("c2", "STORED", None),
            ("c3", "ENCODING", None),
        ] {
            conn.execute(
                "INSERT INTO videos (correlation_id, original_name, origin, status, \
                 sha256_original, encode_profile, created_at, updated_at) \
                 VALUES (?1, 'a.mkv', 'manual', ?2, 'x', ?3, \
                 '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                rusqlite::params![corr, status, profile],
            )
            .unwrap();
        }
        assert_eq!(migrate(&mut conn).unwrap(), MIGRATIONS.len() - 5);
        let rows: Vec<(String, String, Option<String>, Option<String>)> = conn
            .prepare(
                "SELECT correlation_id, encode_status, encode_status_event_id, encode_detail \
                 FROM videos ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                ("c1".to_owned(), "DONE".to_owned(), None, None),
                ("c2".to_owned(), "NONE".to_owned(), None, None),
                ("c3".to_owned(), "NONE".to_owned(), None, None),
            ]
        );
        // New rows default to NONE; the index exists.
        conn.execute(
            "INSERT INTO videos (correlation_id, original_name, origin, status, sha256_original, \
             created_at, updated_at) VALUES ('c4', 'a.mkv', 'manual', 'INGESTED', 'y', 't', 't')",
            [],
        )
        .unwrap();
        let status: String = conn
            .query_row(
                "SELECT encode_status FROM videos WHERE correlation_id = 'c4'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "NONE");
        let idx: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_videos_encode_status'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 1);
    }

    /// Acceptance criterion: the end schema (all migrations) equals design doc 8.2.
    ///
    /// Compares tables with their columns (order irrelevant) and index names, not the SQL text,
    /// because later migrations add columns with `ALTER TABLE`. Compares the full end schema.
    #[test]
    fn schema_matches_design_doc() {
        let doc = include_str!("../../../../docs/design-doc.md");
        let section = doc
            .split("### 8.2 Schema")
            .nth(1)
            .expect("section 8.2 in design doc");
        let sql = section
            .split("```sql")
            .nth(1)
            .and_then(|s| s.split("```").next())
            .expect("sql block in 8.2");
        let doc_conn = fresh();
        doc_conn.execute_batch(sql).unwrap();
        let (doc_tables, doc_indexes) = schema_of(&doc_conn);

        let mut conn = fresh();
        migrate(&mut conn).unwrap();
        let (tables, indexes) = schema_of(&conn);

        assert_eq!(tables, doc_tables);
        assert_eq!(indexes, doc_indexes);
    }

    #[test]
    fn all_tables_and_indexes_exist() {
        let mut conn = fresh();
        migrate(&mut conn).unwrap();
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type IN ('table','index') AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
        let names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for expected in [
            "artist_aliases",
            "artists",
            "duplicate_exceptions",
            "duplicates",
            "events",
            "idx_events_corr",
            "idx_events_type",
            "idx_logs_ts",
            "idx_videos_encode_status",
            "idx_videos_sha256",
            "idx_trash_ulid",
            "idx_videos_status",
            "logs",
            "rejects",
            "sort_info",
            "trash",
            "videos",
            "vpdq_frames",
        ] {
            assert!(names.iter().any(|n| n == expected), "missing {expected}");
        }
    }
}
