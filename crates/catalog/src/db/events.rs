//! Tabelle `events`: unverändertes Event-Log (Design-Doc 4.2, 8.1).
//!
//! `events.id` (ULID) ist Primärschlüssel; [`insert`] ist darum idempotent und dient
//! zugleich als Merkliste verarbeiteter Event-IDs.

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::query::{Where, fetch_page};
use super::{Page, PageRequest, Result, SortDirection};

/// Eine Zeile aus `events`. `data` ist der JSON-Payload als Text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    pub id: String,
    pub r#type: String,
    pub version: i64,
    pub source: String,
    pub time: String,
    pub subject: Option<String>,
    pub correlation_id: Option<String>,
    pub causation_id: Option<String>,
    pub data: String,
}

const COLUMNS: &str =
    "id, type, version, source, time, subject, correlation_id, causation_id, data";

fn map_row(r: &Row<'_>) -> rusqlite::Result<EventRecord> {
    Ok(EventRecord {
        id: r.get(0)?,
        r#type: r.get(1)?,
        version: r.get(2)?,
        source: r.get(3)?,
        time: r.get(4)?,
        subject: r.get(5)?,
        correlation_id: r.get(6)?,
        causation_id: r.get(7)?,
        data: r.get(8)?,
    })
}

/// Speichert ein Event. Liefert `false`, wenn die ID schon vorhanden war (Duplikat-Zustellung).
pub fn insert(conn: &Connection, e: &EventRecord) -> Result<bool> {
    let n = conn.execute(
        "INSERT INTO events (id, type, version, source, time, subject, correlation_id, causation_id, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(id) DO NOTHING",
        params![
            e.id,
            e.r#type,
            e.version,
            e.source,
            e.time,
            e.subject,
            e.correlation_id,
            e.causation_id,
            e.data
        ],
    )?;
    Ok(n == 1)
}

/// Wurde das Event mit dieser ID schon gespeichert?
/// Läuft ein Künstler-Vorlauf? Ja, wenn das letzte `artist.prerun` neuer ist als das letzte
/// `artist.prerun_completed` (bzw. noch keines abgeschlossen wurde).
pub fn artist_prerun_running(conn: &Connection) -> Result<bool> {
    let last = |ty: &str| -> Result<Option<(String, String)>> {
        Ok(conn
            .query_row(
                "SELECT time, id FROM events WHERE type = ?1 ORDER BY time DESC, id DESC LIMIT 1",
                [ty],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    };
    let started = last("artist.prerun")?;
    let done = last("artist.prerun_completed")?;
    Ok(match (started, done) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(s), Some(d)) => s > d,
    })
}

/// Das neueste Event dieses Typs (nach Zeit, dann ID).
pub fn last_of_type(conn: &Connection, ty: &str) -> Result<Option<EventRecord>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM events WHERE type = ?1 ORDER BY time DESC, id DESC LIMIT 1"
            ),
            [ty],
            map_row,
        )
        .optional()?)
}

/// `source` of the newest event of `ty` for the correlation that is not newer than the event
/// `(at_time, at_id)` (by time, then ID), so that a rebuild does not look into the future.
pub fn last_source_of_type(
    conn: &Connection,
    correlation_id: &str,
    ty: &str,
    at_time: &str,
    at_id: &str,
) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT source FROM events WHERE correlation_id = ?1 AND type = ?2
               AND (time < ?3 OR (time = ?3 AND id <= ?4))
             ORDER BY time DESC, id DESC LIMIT 1",
            params![correlation_id, ty, at_time, at_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// `inbox_relpath` aus `video.ingested` der Korrelation (nicht in `videos` gespeichert).
pub fn ingested_inbox_relpath(conn: &Connection, correlation_id: &str) -> Result<Option<String>> {
    let data: Option<String> = conn
        .query_row(
            "SELECT data FROM events WHERE correlation_id = ?1 AND type = 'video.ingested'
             ORDER BY time, id LIMIT 1",
            [correlation_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(data
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
        .and_then(|d| d.get("inbox_relpath")?.as_str().map(str::to_owned)))
}

/// Newest stored event ID (ULIDs sort by creation time).
pub fn last_id(conn: &Connection) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT MAX(id) FROM events", [], |r| r.get(0))?)
}

/// Up to `limit` events with `id > after`, ascending by ID (WebSocket `since` replay).
pub fn after(conn: &Connection, after: &str, limit: usize) -> Result<Vec<EventRecord>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM events WHERE id > ?1 ORDER BY id LIMIT ?2"
    ))?;
    let rows = stmt
        .query_map(params![after, limit as i64], map_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn exists(conn: &Connection, id: &str) -> Result<bool> {
    Ok(conn
        .query_row("SELECT 1 FROM events WHERE id = ?1", [id], |_| Ok(()))
        .optional()?
        .is_some())
}

pub fn get(conn: &Connection, id: &str) -> Result<Option<EventRecord>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM events WHERE id = ?1"),
            [id],
            map_row,
        )
        .optional()?)
}

/// Zeitleiste eines Videos: alle Events einer `correlation_id`, chronologisch.
///
/// Events carry millisecond timestamps, and ULIDs from different services are not ordered
/// within the same millisecond. Ties are therefore ordered causally: an event never comes
/// before its `causation_id` parent from the same millisecond (see [`order_causally`]).
pub fn timeline(conn: &Connection, correlation_id: &str) -> Result<Vec<EventRecord>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM events WHERE correlation_id = ?1 ORDER BY time, id"
    ))?;
    let rows = stmt
        .query_map([correlation_id], map_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(order_causally(rows))
}

/// One page of [`timeline`], for `GET /videos/{id}/events`.
///
/// Pages are cut from the causally ordered timeline, so ties are ordered the same way on every
/// page. A video's timeline holds tens of events, so loading it whole is cheap.
pub fn timeline_page(
    conn: &Connection,
    correlation_id: &str,
    page: PageRequest,
) -> Result<Page<EventRecord>> {
    let all = timeline(conn, correlation_id)?;
    let total = all.len() as u64;
    let offset = usize::try_from(page.offset).unwrap_or(usize::MAX);
    let limit = usize::try_from(page.effective_limit()).unwrap_or(usize::MAX);
    Ok(Page {
        items: all.into_iter().skip(offset).take(limit).collect(),
        total,
        limit: page.effective_limit() as u32,
        offset: page.offset,
    })
}

/// Reorders events with the same `time` so that each one follows its causation parent,
/// if that parent has the same `time`. Otherwise keeps the `(time, id)` order.
/// `events` must already be sorted by `(time, id)`.
fn order_causally(events: Vec<EventRecord>) -> Vec<EventRecord> {
    let mut out = Vec::with_capacity(events.len());
    let mut rest = events.into_iter().peekable();
    while let Some(first) = rest.next() {
        let mut group = vec![first];
        while rest.peek().is_some_and(|e| e.time == group[0].time) {
            group.extend(rest.next());
        }
        // Emit in id order, but hold back an event while its parent is still pending in the
        // same group. A cycle (impossible for valid ids) falls back to id order.
        while !group.is_empty() {
            let ready = group
                .iter()
                .position(|e| {
                    !e.causation_id
                        .as_deref()
                        .is_some_and(|parent| group.iter().any(|p| p.id == parent))
                })
                .unwrap_or(0);
            out.push(group.remove(ready));
        }
    }
    out
}

/// Filter für das Event-Log (Design-Doc 9: Typ, Service, Zeitraum, Video).
#[derive(Debug, Clone, Default)]
pub struct EventFilter {
    /// Exakte Typen; leer = alle.
    pub types: Vec<String>,
    /// Typ-Präfixe (z. B. `"encode."`); ODER-verknüpft mit `types`.
    pub type_prefixes: Vec<String>,
    /// Exakte `source`, z. B. `"analyzer@nas-01"`.
    pub source: Option<String>,
    /// Teilstring im Payload (`data`), ohne Beachtung der Groß-/Kleinschreibung (ASCII).
    pub data_contains: Option<String>,
    /// Präfix von `source`, z. B. `"analyzer"` oder `"analyzer@nas-01"`.
    pub source_prefix: Option<String>,
    pub correlation_id: Option<String>,
    pub subject: Option<String>,
    /// Inklusive Untergrenze für `time` (RFC 3339, gleiches Format wie gespeichert).
    pub time_from: Option<String>,
    /// Exklusive Obergrenze für `time`.
    pub time_to: Option<String>,
    /// Sortierung nach `(time, id)`; Standard: neueste zuerst.
    pub direction: SortDirection,
}

impl EventFilter {
    /// `(type IN (…) OR type LIKE 'präfix%' …)`; ohne Angaben keine Einschränkung.
    fn type_clause(&self, w: &mut Where) {
        if self.type_prefixes.is_empty() {
            w.any_of("type", self.types.iter().cloned().map(Value::Text));
            return;
        }
        let mut parts = Vec::new();
        let mut params = Vec::new();
        if !self.types.is_empty() {
            parts.push(format!(
                "type IN ({})",
                vec!["?"; self.types.len()].join(", ")
            ));
            params.extend(self.types.iter().cloned().map(Value::Text));
        }
        for p in &self.type_prefixes {
            parts.push("type LIKE ? ESCAPE '\\'".to_owned());
            params.push(Value::Text(format!("{}%", super::query::escape_like(p))));
        }
        w.raw(&format!("({})", parts.join(" OR ")), params);
    }

    fn to_where(&self) -> Where {
        let mut w = Where::default();
        self.type_clause(&mut w);
        if let Some(s) = &self.source {
            w.eq("source", s.clone());
        }
        if let Some(q) = &self.data_contains {
            w.contains_any(&["data"], q);
        }
        if let Some(p) = &self.source_prefix {
            w.starts_with("source", p);
        }
        if let Some(c) = &self.correlation_id {
            w.eq("correlation_id", c.clone());
        }
        if let Some(s) = &self.subject {
            w.eq("subject", s.clone());
        }
        if let Some(t) = &self.time_from {
            w.raw("time >= ?", [Value::Text(t.clone())]);
        }
        if let Some(t) = &self.time_to {
            w.raw("time < ?", [Value::Text(t.clone())]);
        }
        w
    }
}

pub fn count(conn: &Connection, filter: &EventFilter) -> Result<u64> {
    let w = filter.to_where();
    let n: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM events{}", w.sql()),
        rusqlite::params_from_iter(w.params.iter()),
        |r| r.get(0),
    )?;
    Ok(n as u64)
}

/// Seitenweise Suche im Event-Log.
pub fn list(
    conn: &Connection,
    filter: &EventFilter,
    page: PageRequest,
) -> Result<Page<EventRecord>> {
    let dir = filter.direction.sql();
    fetch_page(
        conn,
        "events",
        COLUMNS,
        &filter.to_where(),
        &format!("time {dir}, id {dir}"),
        page,
        map_row,
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::testutil;

    pub(crate) fn sample_event(id: &str, corr: &str) -> EventRecord {
        EventRecord {
            id: id.into(),
            r#type: "video.ingested".into(),
            version: 1,
            source: "analyzer@nas-01".into(),
            time: "2026-11-23T19:44:12.381Z".into(),
            subject: Some("video/1".into()),
            correlation_id: Some(corr.into()),
            causation_id: None,
            data: r#"{"a":1}"#.into(),
        }
    }

    #[test]
    fn insert_is_idempotent() {
        let conn = testutil::conn();
        let e = sample_event("01A", "c1");
        assert!(insert(&conn, &e).unwrap());
        assert!(!insert(&conn, &e).unwrap());
        assert!(exists(&conn, "01A").unwrap());
        assert!(!exists(&conn, "01B").unwrap());
        assert_eq!(get(&conn, "01A").unwrap(), Some(e));
        assert_eq!(get(&conn, "nope").unwrap(), None);
    }

    #[test]
    fn last_of_type_and_inbox_relpath() {
        let conn = testutil::conn();
        assert!(last_of_type(&conn, "video.ingested").unwrap().is_none());
        let mut a = sample_event("01A", "c1");
        a.r#type = "video.ingested".into();
        a.data = r#"{"inbox_relpath":"x/y.mkv"}"#.into();
        let mut b = sample_event("01B", "c2");
        b.r#type = "video.ingested".into();
        b.time = "2026-11-23T19:45:00.000Z".into();
        insert(&conn, &a).unwrap();
        insert(&conn, &b).unwrap();
        assert_eq!(
            last_of_type(&conn, "video.ingested").unwrap().unwrap().id,
            "01B"
        );
        assert_eq!(
            ingested_inbox_relpath(&conn, "c1").unwrap().as_deref(),
            Some("x/y.mkv")
        );
        assert_eq!(ingested_inbox_relpath(&conn, "c2").unwrap(), None);
        assert_eq!(ingested_inbox_relpath(&conn, "zz").unwrap(), None);
    }

    fn seed(conn: &Connection) {
        let specs = [
            (
                "01A",
                "c1",
                "video.ingested",
                "analyzer@nas-01",
                "2026-01-01T00:00:01.000Z",
            ),
            (
                "01B",
                "c1",
                "video.probed",
                "analyzer@nas-01",
                "2026-01-01T00:00:02.000Z",
            ),
            (
                "01C",
                "c2",
                "video.ingested",
                "analyzer@nas-02",
                "2026-01-01T00:00:03.000Z",
            ),
            (
                "01D",
                "c1",
                "encode.completed",
                "encoder@macmini",
                "2026-01-01T00:00:04.000Z",
            ),
            (
                "01E",
                "c2",
                "encode.completed",
                "encoder@macmini",
                "2026-01-02T00:00:00.000Z",
            ),
        ];
        for (id, corr, ty, src, time) in specs {
            let mut e = sample_event(id, corr);
            e.r#type = ty.into();
            e.source = src.into();
            e.time = time.into();
            e.subject = Some(format!("video/{corr}"));
            insert(conn, &e).unwrap();
        }
    }

    fn ids(p: &Page<EventRecord>) -> Vec<&str> {
        p.items.iter().map(|e| e.id.as_str()).collect()
    }

    #[test]
    fn list_filters_prefix_source_and_payload() {
        let conn = testutil::conn();
        seed(&conn);
        let n = |f: EventFilter| count(&conn, &f).unwrap();

        let f = EventFilter {
            type_prefixes: vec!["encode.".into()],
            ..Default::default()
        };
        assert_eq!(n(f), 2);
        let f = EventFilter {
            type_prefixes: vec!["encode.".into()],
            types: vec!["video.probed".into()],
            ..Default::default()
        };
        assert_eq!(n(f), 3);
        let f = EventFilter {
            type_prefixes: vec!["enc%".into()],
            ..Default::default()
        };
        assert_eq!(n(f), 0, "LIKE wildcards in prefixes are escaped");
        let f = EventFilter {
            source: Some("analyzer@nas-01".into()),
            ..Default::default()
        };
        assert_eq!(n(f), 2);
        let f = EventFilter {
            data_contains: Some("\"A\"".into()),
            ..Default::default()
        };
        assert_eq!(n(f), 5, "payload text matches case-insensitively");
        let f = EventFilter {
            data_contains: Some("%".into()),
            ..Default::default()
        };
        assert_eq!(n(f), 0);
    }

    #[test]
    fn last_id_and_after() {
        let conn = testutil::conn();
        assert_eq!(last_id(&conn).unwrap(), None);
        seed(&conn);
        assert_eq!(last_id(&conn).unwrap().as_deref(), Some("01E"));
        let ids: Vec<_> = after(&conn, "01B", 2)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(ids, ["01C", "01D"]);
        assert!(after(&conn, "01E", 10).unwrap().is_empty());
    }

    #[test]
    fn timeline_is_chronological() {
        let conn = testutil::conn();
        seed(&conn);
        let t = timeline(&conn, "c1").unwrap();
        let got: Vec<_> = t.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(got, ["01A", "01B", "01D"]);
    }

    #[test]
    fn timeline_orders_same_millisecond_events_causally() {
        let conn = testutil::conn();
        let time = "2026-01-01T00:00:05.000Z";
        // The child's ULID sorts before its parent's (different services, same millisecond).
        for (id, ty, parent) in [
            ("01A", "video.hashed", None),
            ("01P", "video.unique", Some("01Z")),
            ("01Q", "sort.requested", Some("01P")),
            ("01Z", "match.completed", Some("01A")),
        ] {
            let mut e = sample_event(id, "c9");
            e.r#type = ty.into();
            e.time = time.into();
            e.causation_id = parent.map(Into::into);
            insert(&conn, &e).unwrap();
        }
        let t = timeline(&conn, "c9").unwrap();
        let got: Vec<_> = t.iter().map(|e| e.r#type.as_str()).collect();
        let paged: Vec<_> = [0, 2]
            .into_iter()
            .flat_map(|offset| {
                timeline_page(&conn, "c9", PageRequest::new(2, offset))
                    .unwrap()
                    .items
            })
            .map(|e| e.r#type)
            .collect();
        assert_eq!(paged, got);
        assert_eq!(
            timeline_page(&conn, "c9", PageRequest::new(2, 2))
                .unwrap()
                .total,
            4
        );
        assert_eq!(
            got,
            [
                "video.hashed",
                "match.completed",
                "video.unique",
                "sort.requested"
            ]
        );
    }

    #[test]
    fn list_filters_and_pages() {
        let conn = testutil::conn();
        seed(&conn);

        let all = list(&conn, &EventFilter::default(), PageRequest::default()).unwrap();
        assert_eq!(all.total, 5);
        assert_eq!(ids(&all), ["01E", "01D", "01C", "01B", "01A"]);

        let f = EventFilter {
            types: vec!["video.ingested".into(), "video.probed".into()],
            direction: SortDirection::Asc,
            ..Default::default()
        };
        assert_eq!(
            ids(&list(&conn, &f, PageRequest::default()).unwrap()),
            ["01A", "01B", "01C"]
        );

        let f = EventFilter {
            source_prefix: Some("analyzer@".into()),
            ..Default::default()
        };
        assert_eq!(count(&conn, &f).unwrap(), 3);

        let f = EventFilter {
            source_prefix: Some("analyzer@nas-0%".into()),
            ..Default::default()
        };
        assert_eq!(count(&conn, &f).unwrap(), 0, "LIKE wildcards are escaped");

        let f = EventFilter {
            correlation_id: Some("c2".into()),
            ..Default::default()
        };
        assert_eq!(
            ids(&list(&conn, &f, PageRequest::default()).unwrap()),
            ["01E", "01C"]
        );

        let f = EventFilter {
            subject: Some("video/c1".into()),
            ..Default::default()
        };
        assert_eq!(count(&conn, &f).unwrap(), 3);

        let f = EventFilter {
            time_from: Some("2026-01-01T00:00:02.000Z".into()),
            time_to: Some("2026-01-02T00:00:00.000Z".into()),
            direction: SortDirection::Asc,
            ..Default::default()
        };
        assert_eq!(
            ids(&list(&conn, &f, PageRequest::default()).unwrap()),
            ["01B", "01C", "01D"]
        );

        let p = list(&conn, &EventFilter::default(), PageRequest::new(2, 2)).unwrap();
        assert_eq!(p.total, 5);
        assert_eq!(ids(&p), ["01C", "01B"]);
        let p = list(&conn, &EventFilter::default(), PageRequest::new(2, 10)).unwrap();
        assert!(p.items.is_empty());
        assert_eq!(p.total, 5);
    }
}
