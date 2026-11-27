//! Tabelle `trash`: Papierkorb (Design-Doc 7.4, 8.2).
//!
//! Die Datenbank vermerkt nur, was im Papierkorb liegt; das Verschieben und endgültige
//! Löschen der Dateien erledigt der Sorter (`vp.trash.*`).

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::query::{Where, fetch_page};
use super::{Page, PageRequest, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTrashEntry {
    pub video_id: Option<i64>,
    /// Logischer Pfad relativ zu `storage_root`.
    pub path: String,
    /// `original` | `replaced` | `discarded_duplicate` | `reject`
    pub kind: String,
    pub size_bytes: i64,
    pub added_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    pub id: i64,
    pub video_id: Option<i64>,
    pub path: String,
    pub kind: String,
    pub size_bytes: i64,
    pub added_at: String,
    pub purged_at: Option<String>,
    pub restored_at: Option<String>,
    /// ULID des Sorters (`vp.trash.added`); `None`, solange das Event nicht projiziert wurde.
    pub trash_ulid: Option<String>,
}

impl TrashEntry {
    /// Liegt der Eintrag noch im Papierkorb?
    pub fn in_trash(&self) -> bool {
        self.purged_at.is_none() && self.restored_at.is_none()
    }
}

const COLUMNS: &str =
    "id, video_id, path, kind, size_bytes, added_at, purged_at, restored_at, trash_ulid";

/// Bedingung „liegt noch im Papierkorb“.
const IN_TRASH: &str = "purged_at IS NULL AND restored_at IS NULL";

fn map_row(r: &Row<'_>) -> rusqlite::Result<TrashEntry> {
    Ok(TrashEntry {
        id: r.get(0)?,
        video_id: r.get(1)?,
        path: r.get(2)?,
        kind: r.get(3)?,
        size_bytes: r.get(4)?,
        added_at: r.get(5)?,
        purged_at: r.get(6)?,
        restored_at: r.get(7)?,
        trash_ulid: r.get(8)?,
    })
}

/// Vermerkt eine Datei im Papierkorb. Idempotent: liegt unter `path` schon ein Eintrag im
/// Papierkorb, wird dessen ID geliefert.
pub fn insert(conn: &Connection, e: &NewTrashEntry) -> Result<i64> {
    if let Some(id) = conn
        .query_row(
            &format!("SELECT id FROM trash WHERE path = ?1 AND {IN_TRASH} ORDER BY id LIMIT 1"),
            [&e.path],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO trash (video_id, path, kind, size_bytes, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![e.video_id, e.path, e.kind, e.size_bytes, e.added_at],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<TrashEntry>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM trash WHERE id = ?1"),
            [id],
            map_row,
        )
        .optional()?)
}

/// Sucht einen Eintrag über die ULID des Sorters (`trash_id` der Events und Commands).
pub fn get_by_ulid(conn: &Connection, ulid: &str) -> Result<Option<TrashEntry>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM trash WHERE trash_ulid = ?1"),
            [ulid],
            map_row,
        )
        .optional()?)
}

/// ULID des Sorters für den Eintrag (`None`, solange `vp.trash.added` nicht projiziert wurde).
pub fn get_ulid(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT trash_ulid FROM trash WHERE id = ?1", [id], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()?
        .flatten())
}

/// Setzt die ULID des Sorters (nur, wenn noch keine gesetzt ist). Liefert `false`, wenn der
/// Eintrag fehlt oder schon eine ULID trägt.
pub fn set_ulid(conn: &Connection, id: i64, ulid: &str) -> Result<bool> {
    let n = conn.execute(
        "UPDATE trash SET trash_ulid = ?2 WHERE id = ?1 AND trash_ulid IS NULL",
        params![id, ulid],
    )?;
    Ok(n == 1)
}

/// Vermerkt das endgültige Löschen. Liefert `false`, wenn der Eintrag nicht (mehr) im
/// Papierkorb liegt.
pub fn mark_purged(conn: &Connection, id: i64, at: &str) -> Result<bool> {
    let n = conn.execute(
        &format!("UPDATE trash SET purged_at = ?2 WHERE id = ?1 AND {IN_TRASH}"),
        params![id, at],
    )?;
    Ok(n == 1)
}

/// Vermerkt das Wiederherstellen. Liefert `false`, wenn der Eintrag nicht (mehr) im
/// Papierkorb liegt.
pub fn mark_restored(conn: &Connection, id: i64, at: &str) -> Result<bool> {
    let n = conn.execute(
        &format!("UPDATE trash SET restored_at = ?2 WHERE id = ?1 AND {IN_TRASH}"),
        params![id, at],
    )?;
    Ok(n == 1)
}

/// Anzahl und Gesamtgröße der Einträge, die noch im Papierkorb liegen.
pub fn totals(conn: &Connection) -> Result<(u64, u64)> {
    let (n, size): (i64, i64) = conn.query_row(
        &format!("SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM trash WHERE {IN_TRASH}"),
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((n as u64, size as u64))
}

#[derive(Debug, Clone, Default)]
pub struct TrashFilter {
    /// Nur Einträge, die noch im Papierkorb liegen.
    pub in_trash_only: bool,
    /// Nur diese Arten (leer: alle).
    pub kind: Vec<String>,
    pub video_id: Option<i64>,
    pub order: TrashOrder,
}

/// Sortierung der Liste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrashOrder {
    AddedAsc,
    /// Neueste zuerst.
    #[default]
    AddedDesc,
    SizeAsc,
    SizeDesc,
}

impl TrashOrder {
    fn sql(self) -> &'static str {
        match self {
            TrashOrder::AddedAsc => "added_at ASC, id ASC",
            TrashOrder::AddedDesc => "added_at DESC, id DESC",
            TrashOrder::SizeAsc => "size_bytes ASC, id ASC",
            TrashOrder::SizeDesc => "size_bytes DESC, id DESC",
        }
    }
}

/// Zusammenfassung des Papierkorbs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrashSummary {
    pub count: u64,
    pub total_size_bytes: u64,
    pub oldest_added_at: Option<String>,
    /// `(kind, count, size_bytes)`, nach Art sortiert.
    pub by_kind: Vec<(String, u64, u64)>,
}

/// Anzahl, Größe und ältester Eintrag der Dateien, die noch im Papierkorb liegen.
pub fn summary(conn: &Connection) -> Result<TrashSummary> {
    let mut stmt = conn.prepare(&format!(
        "SELECT kind, COUNT(*), COALESCE(SUM(size_bytes), 0), MIN(added_at)
           FROM trash WHERE {IN_TRASH} GROUP BY kind ORDER BY kind"
    ))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = TrashSummary::default();
    for (kind, n, size, oldest) in rows {
        out.count += n as u64;
        out.total_size_bytes += size as u64;
        if out.oldest_added_at.as_ref().is_none_or(|o| oldest < *o) {
            out.oldest_added_at = Some(oldest);
        }
        out.by_kind.push((kind, n as u64, size as u64));
    }
    Ok(out)
}

/// Seitenweise Liste (Standard: neueste zuerst).
pub fn list(
    conn: &Connection,
    filter: &TrashFilter,
    page: PageRequest,
) -> Result<Page<TrashEntry>> {
    let mut w = Where::default();
    if filter.in_trash_only {
        w.raw(IN_TRASH, []);
    }
    w.any_of(
        "kind",
        filter
            .kind
            .iter()
            .map(|k| rusqlite::types::Value::Text(k.clone())),
    );
    if let Some(v) = filter.video_id {
        w.eq("video_id", v);
    }
    fetch_page(
        conn,
        "trash",
        COLUMNS,
        &w,
        filter.order.sql(),
        page,
        map_row,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::db::videos::tests::add;

    fn entry(path: &str, kind: &str, size: i64) -> NewTrashEntry {
        NewTrashEntry {
            video_id: None,
            path: path.into(),
            kind: kind.into(),
            size_bytes: size,
            added_at: "2026-01-01T00:00:00.000Z".into(),
        }
    }

    #[test]
    fn insert_purge_restore_totals_list() {
        let conn = testutil::conn();
        let v = add(&conn, "v1");
        let mut e1 = entry("trash/a.mkv", "original", 100);
        e1.video_id = Some(v);
        let t1 = insert(&conn, &e1).unwrap();
        assert_eq!(insert(&conn, &e1).unwrap(), t1, "idempotent");
        let t2 = insert(&conn, &entry("trash/b.mkv", "reject", 50)).unwrap();
        let t3 = insert(&conn, &entry("trash/c.mkv", "replaced", 25)).unwrap();

        assert!(get(&conn, t1).unwrap().unwrap().in_trash());
        assert!(get(&conn, 999).unwrap().is_none());
        assert_eq!(totals(&conn).unwrap(), (3, 175));

        assert!(mark_purged(&conn, t2, "2026-01-02T00:00:00.000Z").unwrap());
        assert!(!mark_purged(&conn, t2, "later").unwrap(), "already purged");
        assert!(
            !mark_restored(&conn, t2, "later").unwrap(),
            "purged cannot be restored"
        );
        assert!(mark_restored(&conn, t3, "2026-01-02T00:00:00.000Z").unwrap());
        assert!(!mark_purged(&conn, 999, "t").unwrap());

        let e2 = get(&conn, t2).unwrap().unwrap();
        assert!(!e2.in_trash());
        assert_eq!(e2.purged_at.as_deref(), Some("2026-01-02T00:00:00.000Z"));
        assert_eq!(totals(&conn).unwrap(), (1, 100));

        // Gleicher Pfad nach dem Wiederherstellen erneut im Papierkorb → neuer Eintrag.
        let t4 = insert(&conn, &entry("trash/c.mkv", "replaced", 25)).unwrap();
        assert_ne!(t4, t3);

        let ids = |f: TrashFilter| -> Vec<i64> {
            list(&conn, &f, PageRequest::default())
                .unwrap()
                .items
                .into_iter()
                .map(|e| e.id)
                .collect()
        };
        assert_eq!(ids(TrashFilter::default()), [t4, t3, t2, t1]);
        assert_eq!(
            ids(TrashFilter {
                in_trash_only: true,
                ..Default::default()
            }),
            [t4, t1]
        );
        assert_eq!(
            ids(TrashFilter {
                kind: vec!["reject".into()],
                ..Default::default()
            }),
            [t2]
        );
        assert_eq!(
            ids(TrashFilter {
                kind: vec!["reject".into(), "replaced".into()],
                order: TrashOrder::SizeAsc,
                ..Default::default()
            }),
            [t3, t4, t2]
        );
        let sm = summary(&conn).unwrap();
        assert_eq!(
            (sm.count, sm.total_size_bytes),
            (2, 125),
            "t4 (25) and t1 (100)"
        );
        assert_eq!(
            sm.by_kind,
            [
                ("original".to_owned(), 1, 100),
                ("replaced".to_owned(), 1, 25)
            ]
        );
        assert_eq!(
            sm.oldest_added_at.as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(
            ids(TrashFilter {
                video_id: Some(v),
                ..Default::default()
            }),
            [t1]
        );
    }

    #[test]
    fn ulid_is_set_once() {
        let conn = testutil::conn();
        let t = insert(&conn, &entry("trash/a", "original", 1)).unwrap();
        assert_eq!(get_ulid(&conn, t).unwrap(), None);
        assert!(set_ulid(&conn, t, "01JD80A2B4C6D8E0F1G3H5J7K9").unwrap());
        assert!(!set_ulid(&conn, t, "01JD80A2B4C6D8E0F1G3H5J7KA").unwrap());
        assert_eq!(
            get_ulid(&conn, t).unwrap().as_deref(),
            Some("01JD80A2B4C6D8E0F1G3H5J7K9")
        );
        assert_eq!(get_ulid(&conn, 999).unwrap(), None);
    }

    #[test]
    fn video_must_exist() {
        let conn = testutil::conn();
        let mut e = entry("trash/x", "original", 1);
        e.video_id = Some(999);
        assert!(insert(&conn, &e).is_err());
    }
}
