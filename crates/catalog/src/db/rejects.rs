//! Tabelle `rejects` (Design-Doc 5.2, 8.2).

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::query::{Where, fetch_page};
use super::{Page, PageRequest, Result};

/// Erledigung eines Rejects (`resolved`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectResolution {
    Retried,
    Deleted,
}

impl RejectResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retried => "RETRIED",
            Self::Deleted => "DELETED",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewReject {
    /// `None`, wenn die Datei nie ingestiert wurde.
    pub video_id: Option<i64>,
    /// Logischer Pfad relativ zu `storage_root`.
    pub file_path: String,
    pub reason_code: String,
    pub reason_detail: Option<String>,
    pub service: String,
    /// Auslösendes Event (`vp.video.rejected`).
    pub event_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reject {
    pub id: i64,
    pub video_id: Option<i64>,
    pub file_path: String,
    pub reason_code: String,
    pub reason_detail: Option<String>,
    pub service: String,
    pub event_id: Option<String>,
    pub created_at: String,
    /// `None` | `RETRIED` | `DELETED`
    pub resolved: Option<String>,
}

const COLUMNS: &str =
    "id, video_id, file_path, reason_code, reason_detail, service, event_id, created_at, resolved";

fn map_row(r: &Row<'_>) -> rusqlite::Result<Reject> {
    Ok(Reject {
        id: r.get(0)?,
        video_id: r.get(1)?,
        file_path: r.get(2)?,
        reason_code: r.get(3)?,
        reason_detail: r.get(4)?,
        service: r.get(5)?,
        event_id: r.get(6)?,
        created_at: r.get(7)?,
        resolved: r.get(8)?,
    })
}

/// Legt einen Reject an. Ist `event_id` gesetzt und existiert schon ein Reject zu diesem
/// Event, wird dessen ID geliefert (idempotent bei wiederholter Zustellung).
pub fn insert(conn: &Connection, r: &NewReject) -> Result<i64> {
    if let Some(event_id) = &r.event_id
        && let Some(id) = conn
            .query_row(
                "SELECT id FROM rejects WHERE event_id = ?1 ORDER BY id LIMIT 1",
                [event_id],
                |row| row.get(0),
            )
            .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO rejects (video_id, file_path, reason_code, reason_detail, service,
                              event_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            r.video_id,
            r.file_path,
            r.reason_code,
            r.reason_detail,
            r.service,
            r.event_id,
            r.created_at
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Reject>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM rejects WHERE id = ?1"),
            [id],
            map_row,
        )
        .optional()?)
}

/// Markiert einen Reject als erledigt. Liefert `false`, wenn er nicht existiert.
pub fn set_resolved(conn: &Connection, id: i64, resolution: RejectResolution) -> Result<bool> {
    let n = conn.execute(
        "UPDATE rejects SET resolved = ?2 WHERE id = ?1",
        params![id, resolution.as_str()],
    )?;
    Ok(n == 1)
}

/// Markiert alle noch offenen Rejects eines Videos als erledigt; bereits erledigte bleiben
/// unverändert (idempotent). Liefert die Anzahl der geänderten Zeilen.
pub fn resolve_open_for_video(
    conn: &Connection,
    video_id: i64,
    resolution: RejectResolution,
) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE rejects SET resolved = ?2 WHERE video_id = ?1 AND resolved IS NULL",
        params![video_id, resolution.as_str()],
    )?)
}

/// Markiert die noch offenen Rejects eines Videos mit genau diesem Pfad als erledigt.
/// Idempotent; liefert die Anzahl der geänderten Zeilen.
pub fn resolve_open_by_path(
    conn: &Connection,
    video_id: i64,
    file_path: &str,
    resolution: RejectResolution,
) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE rejects SET resolved = ?3
         WHERE video_id = ?1 AND file_path = ?2 AND resolved IS NULL",
        params![video_id, file_path, resolution.as_str()],
    )?)
}

/// Öffnet die als `DELETED` markierten Rejects eines Videos wieder (Wiederherstellen aus dem
/// Papierkorb) und setzt `file_path` auf den tatsächlichen Ort. Liefert die Anzahl der Zeilen.
pub fn reopen_deleted_for_video(
    conn: &Connection,
    video_id: i64,
    file_path: &str,
) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE rejects SET resolved = NULL, file_path = ?2
         WHERE video_id = ?1 AND resolved = 'DELETED'",
        params![video_id, file_path],
    )?)
}

/// Filter auf den Bearbeitungsstand eines Rejects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResolvedFilter {
    /// Nur offene (`resolved IS NULL`).
    Open,
    Retried,
    Deleted,
    /// Kein Filter.
    #[default]
    Any,
}

#[derive(Debug, Clone, Default)]
pub struct RejectFilter {
    pub resolved: ResolvedFilter,
    pub service: Option<String>,
    /// Leer = alle Gründe.
    pub reason_codes: Vec<String>,
    pub video_id: Option<i64>,
}

/// Seitenweise Liste, neueste zuerst.
pub fn list(conn: &Connection, filter: &RejectFilter, page: PageRequest) -> Result<Page<Reject>> {
    let mut w = Where::default();
    match filter.resolved {
        ResolvedFilter::Open => w.raw("resolved IS NULL", std::iter::empty::<Value>()),
        ResolvedFilter::Retried => w.eq("resolved", RejectResolution::Retried.as_str().to_owned()),
        ResolvedFilter::Deleted => w.eq("resolved", RejectResolution::Deleted.as_str().to_owned()),
        ResolvedFilter::Any => {}
    }
    if let Some(s) = &filter.service {
        w.eq("service", s.clone());
    }
    w.any_of(
        "reason_code",
        filter.reason_codes.iter().map(|c| Value::Text(c.clone())),
    );
    if let Some(v) = filter.video_id {
        w.eq("video_id", v);
    }
    fetch_page(conn, "rejects", COLUMNS, &w, "id DESC", page, map_row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::events::{self, tests::sample_event};
    use crate::db::testutil;
    use crate::db::videos::tests::add;

    fn new_reject(event_id: Option<&str>) -> NewReject {
        NewReject {
            video_id: None,
            file_path: "inbox/broken.avi".into(),
            reason_code: "PROBE_FAILED".into(),
            reason_detail: Some("moov atom not found".into()),
            service: "analyzer".into(),
            event_id: event_id.map(Into::into),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        }
    }

    #[test]
    fn insert_get_resolve() {
        let conn = testutil::conn();
        let id = insert(&conn, &new_reject(None)).unwrap();
        let r = get(&conn, id).unwrap().unwrap();
        assert_eq!(r.file_path, "inbox/broken.avi");
        assert_eq!(r.resolved, None);
        assert!(set_resolved(&conn, id, RejectResolution::Retried).unwrap());
        assert_eq!(
            get(&conn, id).unwrap().unwrap().resolved.as_deref(),
            Some("RETRIED")
        );
        assert!(set_resolved(&conn, id, RejectResolution::Deleted).unwrap());
        assert_eq!(
            get(&conn, id).unwrap().unwrap().resolved.as_deref(),
            Some("DELETED")
        );
        assert!(!set_resolved(&conn, 999, RejectResolution::Deleted).unwrap());
        assert!(get(&conn, 999).unwrap().is_none());
    }

    #[test]
    fn insert_is_idempotent_per_event() {
        let conn = testutil::conn();
        events::insert(&conn, &sample_event("01E", "c1")).unwrap();
        let a = insert(&conn, &new_reject(Some("01E"))).unwrap();
        let b = insert(&conn, &new_reject(Some("01E"))).unwrap();
        assert_eq!(a, b);
        assert!(
            insert(&conn, &new_reject(Some("missing"))).is_err(),
            "foreign key"
        );
    }

    #[test]
    fn list_filters() {
        let conn = testutil::conn();
        let v = add(&conn, "c1");
        let r1 = insert(&conn, &new_reject(None)).unwrap();
        let mut nr = new_reject(None);
        nr.video_id = Some(v);
        nr.service = "encoder".into();
        nr.reason_code = "ENCODE_FAILED".into();
        let r2 = insert(&conn, &nr).unwrap();
        set_resolved(&conn, r1, RejectResolution::Retried).unwrap();

        let ids = |f: RejectFilter| -> Vec<i64> {
            list(&conn, &f, PageRequest::default())
                .unwrap()
                .items
                .into_iter()
                .map(|r| r.id)
                .collect()
        };
        assert_eq!(ids(RejectFilter::default()), [r2, r1]);
        assert_eq!(
            ids(RejectFilter {
                resolved: ResolvedFilter::Open,
                ..Default::default()
            }),
            [r2]
        );
        assert_eq!(
            ids(RejectFilter {
                service: Some("analyzer".into()),
                ..Default::default()
            }),
            [r1]
        );
        assert_eq!(
            ids(RejectFilter {
                reason_codes: vec!["ENCODE_FAILED".into()],
                video_id: Some(v),
                ..Default::default()
            }),
            [r2]
        );
    }
}
