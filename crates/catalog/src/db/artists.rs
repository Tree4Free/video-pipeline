//! Tabellen `artists` und `artist_aliases` (Design-Doc 7.3, 8.2).
//!
//! Die Normalisierung zu `match_key` / `alias_key` (klein, ohne Akzente, NFC) ist Sache des
//! Aufrufers; diese Schicht speichert und vergleicht die Schlüssel nur.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artist {
    pub id: i64,
    pub name: String,
    pub match_key: String,
    /// `separator` | `import` | `manual`
    pub source: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewArtist {
    pub name: String,
    pub match_key: String,
    pub source: String,
    pub created_at: String,
}

const COLUMNS: &str = "id, name, match_key, source, created_at";

fn map_row(r: &Row<'_>) -> rusqlite::Result<Artist> {
    Ok(Artist {
        id: r.get(0)?,
        name: r.get(1)?,
        match_key: r.get(2)?,
        source: r.get(3)?,
        created_at: r.get(4)?,
    })
}

/// Legt einen Künstler an. Idempotent über `match_key`: existiert er schon, wird die
/// vorhandene ID geliefert. Ein anderer Künstler mit gleichem `name` ist ein Fehler.
pub fn insert(conn: &Connection, a: &NewArtist) -> Result<i64> {
    conn.execute(
        "INSERT INTO artists (name, match_key, source, created_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(match_key) DO NOTHING",
        params![a.name, a.match_key, a.source, a.created_at],
    )?;
    Ok(conn.query_row(
        "SELECT id FROM artists WHERE match_key = ?1",
        [&a.match_key],
        |r| r.get(0),
    )?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Artist>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM artists WHERE id = ?1"),
            [id],
            map_row,
        )
        .optional()?)
}

pub fn get_by_name(conn: &Connection, name: &str) -> Result<Option<Artist>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM artists WHERE name = ?1"),
            [name],
            map_row,
        )
        .optional()?)
}

/// Sucht einen Künstler über einen normalisierten Schlüssel: zuerst `match_key`, dann Aliasse.
pub fn find_by_key(conn: &Connection, key: &str) -> Result<Option<Artist>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM artists WHERE match_key = ?1
                 UNION ALL
                 SELECT a.id, a.name, a.match_key, a.source, a.created_at
                   FROM artist_aliases al JOIN artists a ON a.id = al.artist_id
                  WHERE al.alias_key = ?1
                 LIMIT 1"
            ),
            [key],
            map_row,
        )
        .optional()?)
}

/// Alle Künstler, nach Name sortiert (die Künstlerliste ist klein; kein Paging nötig).
pub fn list(conn: &Connection) -> Result<Vec<Artist>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM artists ORDER BY name"))?;
    let rows = stmt
        .query_map([], map_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Anzahl der Videos je Künstler (nur Zuordnungen in `sort_info`; Künstler ohne Video fehlen).
pub fn video_counts(conn: &Connection) -> Result<HashMap<i64, u64>> {
    let mut stmt = conn.prepare(
        "SELECT artist_id, COUNT(*) FROM sort_info WHERE artist_id IS NOT NULL GROUP BY artist_id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

/// Anzahl der Videos eines Künstlers.
pub fn video_count(conn: &Connection, artist_id: i64) -> Result<u64> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sort_info WHERE artist_id = ?1",
        [artist_id],
        |r| r.get(0),
    )?;
    Ok(n as u64)
}

/// Benennt einen Künstler um. Liefert `false`, wenn er nicht existiert.
pub fn rename(conn: &Connection, id: i64, new_name: &str, new_match_key: &str) -> Result<bool> {
    let n = conn.execute(
        "UPDATE artists SET name = ?2, match_key = ?3 WHERE id = ?1",
        params![id, new_name, new_match_key],
    )?;
    Ok(n == 1)
}

/// Führt `from` in `into` zusammen: Aliasse und Zuordnungen in `sort_info` wandern zu
/// `into`, der `match_key` von `from` wird Alias von `into`, `from` wird gelöscht.
///
/// Besteht aus mehreren Anweisungen und muss darum in einer Transaktion laufen
/// (siehe [`crate::db::Writer::transaction`]).
pub fn merge(conn: &Connection, from: i64, into: i64) -> Result<bool> {
    if from == into {
        return Ok(false);
    }
    let Some(source) = get(conn, from)? else {
        return Ok(false);
    };
    if get(conn, into)?.is_none() {
        return Ok(false);
    }
    conn.execute(
        "UPDATE artist_aliases SET artist_id = ?2 WHERE artist_id = ?1",
        params![from, into],
    )?;
    conn.execute(
        "UPDATE sort_info SET artist_id = ?2 WHERE artist_id = ?1",
        params![from, into],
    )?;
    conn.execute(
        "UPDATE sort_info SET suggested_artist_id = ?2 WHERE suggested_artist_id = ?1",
        params![from, into],
    )?;
    conn.execute("DELETE FROM artists WHERE id = ?1", [from])?;
    add_alias(conn, &source.match_key, into)?;
    Ok(true)
}

/// Deletes an artist. Aliases go with it (cascade); `sort_info.suggested_artist_id` has no
/// `ON DELETE` rule, so suggestions are cleared first. Callers must ensure no video is
/// assigned (`sort_info.artist_id`). Returns `false` if the artist does not exist.
///
/// Multiple statements: run inside a transaction.
pub fn delete(conn: &Connection, id: i64) -> Result<bool> {
    conn.execute(
        "UPDATE sort_info SET suggested_artist_id = NULL WHERE suggested_artist_id = ?1",
        [id],
    )?;
    let n = conn.execute("DELETE FROM artists WHERE id = ?1", [id])?;
    Ok(n == 1)
}

/// Fügt einen Alias hinzu. Idempotent; gehört der Alias schon einem anderen Künstler,
/// wird er umgehängt.
pub fn add_alias(conn: &Connection, alias_key: &str, artist_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO artist_aliases (alias_key, artist_id) VALUES (?1, ?2)
         ON CONFLICT(alias_key) DO UPDATE SET artist_id = excluded.artist_id",
        params![alias_key, artist_id],
    )?;
    Ok(())
}

pub fn remove_alias(conn: &Connection, alias_key: &str) -> Result<bool> {
    let n = conn.execute(
        "DELETE FROM artist_aliases WHERE alias_key = ?1",
        [alias_key],
    )?;
    Ok(n == 1)
}

pub fn aliases(conn: &Connection, artist_id: i64) -> Result<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT alias_key FROM artist_aliases WHERE artist_id = ?1 ORDER BY alias_key")?;
    let rows = stmt
        .query_map([artist_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::sort_info::{self, SortInfo};
    use crate::db::testutil;
    use crate::db::videos::tests::add;

    pub(crate) fn new_artist(name: &str) -> NewArtist {
        NewArtist {
            name: name.into(),
            match_key: name.to_lowercase(),
            source: "manual".into(),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        }
    }

    #[test]
    fn insert_get_list_rename() {
        let conn = testutil::conn();
        let b = insert(&conn, &new_artist("Beta")).unwrap();
        let a = insert(&conn, &new_artist("Alpha")).unwrap();
        assert_eq!(
            insert(&conn, &new_artist("Alpha")).unwrap(),
            a,
            "idempotent"
        );
        let mut dup_name = new_artist("Alpha");
        dup_name.match_key = "other".into();
        assert!(insert(&conn, &dup_name).is_err(), "name is unique");

        assert_eq!(get(&conn, a).unwrap().unwrap().name, "Alpha");
        assert_eq!(get_by_name(&conn, "Beta").unwrap().unwrap().id, b);
        assert!(get(&conn, 999).unwrap().is_none());
        let names: Vec<_> = list(&conn).unwrap().into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["Alpha", "Beta"]);

        assert!(rename(&conn, a, "Aleph", "aleph").unwrap());
        assert!(!rename(&conn, 999, "x", "x").unwrap());
        let got = get(&conn, a).unwrap().unwrap();
        assert_eq!(
            (got.name.as_str(), got.match_key.as_str()),
            ("Aleph", "aleph")
        );
    }

    #[test]
    fn aliases_and_lookup() {
        let conn = testutil::conn();
        let a = insert(&conn, &new_artist("Alpha")).unwrap();
        let b = insert(&conn, &new_artist("Beta")).unwrap();
        add_alias(&conn, "alf", a).unwrap();
        add_alias(&conn, "alf", a).unwrap();
        add_alias(&conn, "al", a).unwrap();
        assert_eq!(aliases(&conn, a).unwrap(), ["al", "alf"]);
        assert_eq!(find_by_key(&conn, "alpha").unwrap().unwrap().id, a);
        assert_eq!(find_by_key(&conn, "alf").unwrap().unwrap().id, a);
        assert!(find_by_key(&conn, "zzz").unwrap().is_none());

        add_alias(&conn, "alf", b).unwrap();
        assert_eq!(find_by_key(&conn, "alf").unwrap().unwrap().id, b);
        assert!(remove_alias(&conn, "alf").unwrap());
        assert!(!remove_alias(&conn, "alf").unwrap());
        assert!(add_alias(&conn, "x", 999).is_err(), "foreign key");
    }

    #[test]
    fn video_counts_group_by_artist() {
        let conn = testutil::conn();
        let a = insert(&conn, &new_artist("Alpha")).unwrap();
        insert(&conn, &new_artist("Beta")).unwrap();
        for (i, artist) in [Some(a), Some(a), None].into_iter().enumerate() {
            let v = add(&conn, &format!("v{i}"));
            sort_info::upsert(
                &conn,
                &SortInfo {
                    video_id: v,
                    artist_id: artist,
                    title: "t".into(),
                    rule: "manual".into(),
                    suggested_artist_id: None,
                },
            )
            .unwrap();
        }
        let counts = video_counts(&conn).unwrap();
        assert_eq!(counts.len(), 1);
        assert_eq!(counts[&a], 2);
    }

    #[test]
    fn aliases_cascade_on_artist_delete() {
        let conn = testutil::conn();
        let a = insert(&conn, &new_artist("Alpha")).unwrap();
        add_alias(&conn, "alf", a).unwrap();
        conn.execute("DELETE FROM artists WHERE id = ?1", [a])
            .unwrap();
        assert!(find_by_key(&conn, "alf").unwrap().is_none());
    }

    #[test]
    fn delete_clears_suggestions_and_aliases() {
        let mut conn = testutil::conn();
        let a = insert(&conn, &new_artist("Alpha")).unwrap();
        add_alias(&conn, "alf", a).unwrap();
        let v = add(&conn, "v1");
        sort_info::upsert(
            &conn,
            &SortInfo {
                video_id: v,
                artist_id: None,
                title: "t".into(),
                rule: "unorganized".into(),
                suggested_artist_id: Some(a),
            },
        )
        .unwrap();
        let tx = conn.transaction().unwrap();
        assert!(delete(&tx, a).unwrap());
        tx.commit().unwrap();
        assert!(get(&conn, a).unwrap().is_none());
        assert!(find_by_key(&conn, "alf").unwrap().is_none());
        assert_eq!(
            sort_info::get(&conn, v)
                .unwrap()
                .unwrap()
                .suggested_artist_id,
            None
        );
        assert!(!delete(&conn, a).unwrap(), "already gone");
    }

    #[test]
    fn merge_moves_everything() {
        let mut conn = testutil::conn();
        let from = insert(&conn, &new_artist("Alpha")).unwrap();
        let into = insert(&conn, &new_artist("Beta")).unwrap();
        add_alias(&conn, "alf", from).unwrap();
        let v1 = add(&conn, "v1");
        let v2 = add(&conn, "v2");
        sort_info::upsert(
            &conn,
            &SortInfo {
                video_id: v1,
                artist_id: Some(from),
                title: "t1".into(),
                rule: "separator".into(),
                suggested_artist_id: None,
            },
        )
        .unwrap();
        sort_info::upsert(
            &conn,
            &SortInfo {
                video_id: v2,
                artist_id: None,
                title: "t2".into(),
                rule: "unorganized".into(),
                suggested_artist_id: Some(from),
            },
        )
        .unwrap();

        let tx = conn.transaction().unwrap();
        assert!(merge(&tx, from, into).unwrap());
        tx.commit().unwrap();

        assert!(get(&conn, from).unwrap().is_none());
        assert_eq!(aliases(&conn, into).unwrap(), ["alf", "alpha"]);
        assert_eq!(find_by_key(&conn, "alpha").unwrap().unwrap().id, into);
        assert_eq!(
            sort_info::get(&conn, v1).unwrap().unwrap().artist_id,
            Some(into)
        );
        assert_eq!(
            sort_info::get(&conn, v2)
                .unwrap()
                .unwrap()
                .suggested_artist_id,
            Some(into)
        );

        assert!(!merge(&conn, into, into).unwrap());
        assert!(!merge(&conn, 999, into).unwrap());
        assert!(!merge(&conn, into, 999).unwrap());
    }
}
