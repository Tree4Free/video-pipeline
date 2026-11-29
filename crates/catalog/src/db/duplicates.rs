//! Tabellen `duplicates` und `duplicate_exceptions` (Design-Doc 5.6–5.8, 8.2).

use std::fmt;
use std::str::FromStr;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, Value, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::query::{Where, fetch_page};
use super::{DbError, Page, PageRequest, Result};

/// Bearbeitungsstand eines Duplikatfalls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DuplicateStatus {
    Open,
    Replaced,
    Discarded,
    NotDuplicate,
}

impl DuplicateStatus {
    pub const ALL: [DuplicateStatus; 4] = [
        Self::Open,
        Self::Replaced,
        Self::Discarded,
        Self::NotDuplicate,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Replaced => "REPLACED",
            Self::Discarded => "DISCARDED",
            Self::NotDuplicate => "NOT_DUPLICATE",
        }
    }
}

impl fmt::Display for DuplicateStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DuplicateStatus {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| DbError::InvalidValue {
                column: "duplicates.status",
                value: s.to_owned(),
            })
    }
}

impl ToSql for DuplicateStatus {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for DuplicateStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value
            .as_str()?
            .parse()
            .map_err(|e: DbError| FromSqlError::Other(Box::new(e)))
    }
}

/// Daten eines neu erkannten Duplikats (`vp.video.duplicate_detected`).
#[derive(Debug, Clone, PartialEq)]
pub struct NewDuplicate {
    /// Neue Datei.
    pub video_id: i64,
    /// Bestandsvideo.
    pub existing_id: i64,
    /// `exact` | `perceptual` | `partial`
    pub match_type: String,
    pub query_match_pct: Option<f64>,
    pub target_match_pct: Option<f64>,
    pub new_is_better: Option<bool>,
    /// JSON mit Einzelkriterien des Qualitätsvergleichs.
    pub comparison: Option<String>,
    /// JSON mit den verwendeten Schwellwerten.
    pub thresholds: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Duplicate {
    pub id: i64,
    pub video_id: i64,
    pub existing_id: i64,
    pub match_type: String,
    pub query_match_pct: Option<f64>,
    pub target_match_pct: Option<f64>,
    pub new_is_better: Option<bool>,
    pub comparison: Option<String>,
    pub thresholds: Option<String>,
    pub status: DuplicateStatus,
    pub resolved_by: Option<String>,
    pub resolved_at: Option<String>,
}

const COLUMNS: &str = "id, video_id, existing_id, match_type, query_match_pct, target_match_pct, \
    new_is_better, comparison, thresholds, status, resolved_by, resolved_at";

fn map_row(r: &Row<'_>) -> rusqlite::Result<Duplicate> {
    Ok(Duplicate {
        id: r.get(0)?,
        video_id: r.get(1)?,
        existing_id: r.get(2)?,
        match_type: r.get(3)?,
        query_match_pct: r.get(4)?,
        target_match_pct: r.get(5)?,
        new_is_better: r.get(6)?,
        comparison: r.get(7)?,
        thresholds: r.get(8)?,
        status: r.get(9)?,
        resolved_by: r.get(10)?,
        resolved_at: r.get(11)?,
    })
}

/// Legt einen offenen Duplikatfall an und liefert seine ID.
pub fn insert(conn: &Connection, d: &NewDuplicate) -> Result<i64> {
    conn.execute(
        "INSERT INTO duplicates (video_id, existing_id, match_type, query_match_pct,
             target_match_pct, new_is_better, comparison, thresholds, status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            d.video_id,
            d.existing_id,
            d.match_type,
            d.query_match_pct,
            d.target_match_pct,
            d.new_is_better,
            d.comparison,
            d.thresholds,
            DuplicateStatus::Open
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Duplicate>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM duplicates WHERE id = ?1"),
            [id],
            map_row,
        )
        .optional()?)
}

/// Offener Fall für ein Paar (neue Datei, Bestand), falls vorhanden – zum idempotenten
/// Anlegen bei wiederholter Zustellung.
pub fn find_open(conn: &Connection, video_id: i64, existing_id: i64) -> Result<Option<Duplicate>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM duplicates
                 WHERE video_id = ?1 AND existing_id = ?2 AND status = 'OPEN'
                 ORDER BY id LIMIT 1"
            ),
            params![video_id, existing_id],
            map_row,
        )
        .optional()?)
}

/// Alle Fälle, an denen ein Video beteiligt ist (als neue Datei oder als Bestand).
pub fn for_video(conn: &Connection, video_id: i64) -> Result<Vec<Duplicate>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM duplicates WHERE video_id = ?1 OR existing_id = ?1 ORDER BY id"
    ))?;
    let rows = stmt
        .query_map([video_id], map_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Alle offenen Fälle, aufsteigend nach ID.
pub fn list_open(conn: &Connection) -> Result<Vec<Duplicate>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM duplicates WHERE status = 'OPEN' ORDER BY id"
    ))?;
    let rows = stmt
        .query_map([], map_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Schließt einen Fall ab. Liefert `false`, wenn er nicht existiert.
pub fn resolve(
    conn: &Connection,
    id: i64,
    status: DuplicateStatus,
    resolved_by: &str,
    resolved_at: &str,
) -> Result<bool> {
    let n = conn.execute(
        "UPDATE duplicates SET status = ?2, resolved_by = ?3, resolved_at = ?4 WHERE id = ?1",
        params![id, status, resolved_by, resolved_at],
    )?;
    Ok(n == 1)
}

#[derive(Debug, Clone, Default)]
pub struct DuplicateFilter {
    /// Leer = alle.
    pub statuses: Vec<DuplicateStatus>,
    pub match_type: Option<String>,
}

/// Seitenweise Liste, älteste zuerst.
pub fn list(
    conn: &Connection,
    filter: &DuplicateFilter,
    page: PageRequest,
) -> Result<Page<Duplicate>> {
    let mut w = Where::default();
    w.any_of(
        "status",
        filter
            .statuses
            .iter()
            .map(|s| Value::Text(s.as_str().into())),
    );
    if let Some(m) = &filter.match_type {
        w.eq("match_type", m.clone());
    }
    fetch_page(conn, "duplicates", COLUMNS, &w, "id ASC", page, map_row)
}

/// Zeitpunkt der Erkennung: `video.duplicate_detected` zum Vorgang der neuen Datei,
/// sonst deren `created_at`. `None`, wenn das Video fehlt.
pub fn detected_at(conn: &Connection, dup: &Duplicate) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT COALESCE(
                 (SELECT MIN(e.time) FROM events e
                  WHERE e.type = 'video.duplicate_detected' AND e.correlation_id = v.correlation_id),
                 v.created_at)
             FROM videos v WHERE v.id = ?1",
            [dup.video_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Ordnet ein Paar kanonisch (kleinere ID zuerst), damit (a, b) und (b, a) gleich sind.
fn ordered(a: i64, b: i64) -> (i64, i64) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Markiert ein Paar als „kein Duplikat“. Idempotent; Reihenfolge egal.
pub fn add_exception(conn: &Connection, a: i64, b: i64) -> Result<bool> {
    let (a, b) = ordered(a, b);
    let n = conn.execute(
        "INSERT INTO duplicate_exceptions (video_a, video_b) VALUES (?1, ?2)
         ON CONFLICT DO NOTHING",
        params![a, b],
    )?;
    Ok(n == 1)
}

pub fn remove_exception(conn: &Connection, a: i64, b: i64) -> Result<bool> {
    let (a, b) = ordered(a, b);
    let n = conn.execute(
        "DELETE FROM duplicate_exceptions WHERE video_a = ?1 AND video_b = ?2",
        params![a, b],
    )?;
    Ok(n == 1)
}

pub fn is_exception(conn: &Connection, a: i64, b: i64) -> Result<bool> {
    let (a, b) = ordered(a, b);
    Ok(conn
        .query_row(
            "SELECT 1 FROM duplicate_exceptions WHERE video_a = ?1 AND video_b = ?2",
            params![a, b],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Alle Ausnahmen als Paare `(kleinere ID, größere ID)`.
pub fn list_exceptions(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn
        .prepare("SELECT video_a, video_b FROM duplicate_exceptions ORDER BY video_a, video_b")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::db::videos::tests::add;

    fn new_dup(video_id: i64, existing_id: i64) -> NewDuplicate {
        NewDuplicate {
            video_id,
            existing_id,
            match_type: "perceptual".into(),
            query_match_pct: Some(95.0),
            target_match_pct: Some(90.0),
            new_is_better: Some(true),
            comparison: Some(r#"{"height":"new"}"#.into()),
            thresholds: Some(r#"{"distance_tolerance":31}"#.into()),
        }
    }

    #[test]
    fn status_roundtrip() {
        for s in DuplicateStatus::ALL {
            assert_eq!(s.as_str().parse::<DuplicateStatus>().unwrap(), s);
        }
        assert!("x".parse::<DuplicateStatus>().is_err());
    }

    #[test]
    fn insert_get_resolve_list() {
        let conn = testutil::conn();
        let a = add(&conn, "a");
        let b = add(&conn, "b");
        let c = add(&conn, "c");

        let d1 = insert(&conn, &new_dup(b, a)).unwrap();
        let mut nd = new_dup(c, a);
        nd.match_type = "partial".into();
        nd.new_is_better = None;
        let d2 = insert(&conn, &nd).unwrap();

        let got = get(&conn, d1).unwrap().unwrap();
        assert_eq!(got.status, DuplicateStatus::Open);
        assert_eq!(got.new_is_better, Some(true));
        assert_eq!(got.query_match_pct, Some(95.0));
        assert!(get(&conn, 999).unwrap().is_none());

        assert_eq!(find_open(&conn, b, a).unwrap().unwrap().id, d1);
        assert!(find_open(&conn, a, b).unwrap().is_none());

        let ids = |v: Vec<Duplicate>| v.into_iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(ids(for_video(&conn, a).unwrap()), [d1, d2]);
        assert_eq!(ids(for_video(&conn, c).unwrap()), [d2]);

        assert!(
            resolve(
                &conn,
                d1,
                DuplicateStatus::Replaced,
                "admin",
                "2026-01-01T00:00:00.000Z"
            )
            .unwrap()
        );
        assert!(!resolve(&conn, 999, DuplicateStatus::Replaced, "admin", "t").unwrap());
        let got = get(&conn, d1).unwrap().unwrap();
        assert_eq!(got.status, DuplicateStatus::Replaced);
        assert_eq!(got.resolved_by.as_deref(), Some("admin"));
        assert!(find_open(&conn, b, a).unwrap().is_none());

        let open = list(
            &conn,
            &DuplicateFilter {
                statuses: vec![DuplicateStatus::Open],
                ..Default::default()
            },
            PageRequest::default(),
        )
        .unwrap();
        assert_eq!(open.total, 1);
        assert_eq!(open.items[0].id, d2);

        let partial = list(
            &conn,
            &DuplicateFilter {
                match_type: Some("partial".into()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .unwrap();
        assert_eq!(ids(partial.items), [d2]);
        assert_eq!(
            list(&conn, &DuplicateFilter::default(), PageRequest::default())
                .unwrap()
                .total,
            2
        );
    }

    #[test]
    fn insert_requires_existing_videos() {
        let conn = testutil::conn();
        let a = add(&conn, "a");
        assert!(insert(&conn, &new_dup(a, 999)).is_err());
    }

    #[test]
    fn exceptions_are_unordered_and_idempotent() {
        let conn = testutil::conn();
        let a = add(&conn, "a");
        let b = add(&conn, "b");
        assert!(!is_exception(&conn, a, b).unwrap());
        assert!(add_exception(&conn, b, a).unwrap());
        assert!(!add_exception(&conn, a, b).unwrap());
        assert!(is_exception(&conn, a, b).unwrap());
        assert!(is_exception(&conn, b, a).unwrap());
        assert_eq!(list_exceptions(&conn).unwrap(), [(a, b)]);
        assert!(remove_exception(&conn, b, a).unwrap());
        assert!(!remove_exception(&conn, b, a).unwrap());
        assert!(list_exceptions(&conn).unwrap().is_empty());
        assert!(add_exception(&conn, a, 999).is_err(), "foreign key");
    }
}
