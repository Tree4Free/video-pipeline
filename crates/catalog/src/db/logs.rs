//! Forwarded application logs (`logs` table, issue #370, design doc 8.2).
//!
//! Insert in batches, keyset-paged search (`ORDER BY ts DESC, id DESC`) and chunked pruning.
//! The same filter semantics are available in memory ([`LogFilter::matches`]) for the live
//! channel, so REST and WebSocket cannot drift apart.

use std::collections::HashMap;

use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value as Json};

use super::Result;
use super::query::Where;

/// Severity; the number is the stored value (smaller = more severe).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "ERROR",
            LogLevel::Warn => "WARN",
            LogLevel::Info => "INFO",
            LogLevel::Debug => "DEBUG",
            LogLevel::Trace => "TRACE",
        }
    }

    /// Case-insensitive name.
    pub fn parse(s: &str) -> Option<Self> {
        [
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ]
        .into_iter()
        .find(|l| l.as_str().eq_ignore_ascii_case(s))
    }

    fn from_db(n: i64) -> Option<Self> {
        match n {
            1 => Some(LogLevel::Error),
            2 => Some(LogLevel::Warn),
            3 => Some(LogLevel::Info),
            4 => Some(LogLevel::Debug),
            5 => Some(LogLevel::Trace),
            _ => None,
        }
    }
}

impl Serialize for LogLevel {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// A log record to store.
#[derive(Debug, Clone, PartialEq)]
pub struct NewLog {
    /// RFC 3339 UTC with milliseconds.
    pub ts: String,
    pub service: String,
    pub instance: String,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
    pub fields: Map<String, Json>,
    /// Video ULID (`videos.correlation_id`).
    pub video_ulid: Option<String>,
}

/// A stored log record; serializes exactly like an item of `GET /logs`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredLog {
    pub id: i64,
    pub ts: String,
    pub service: String,
    pub instance: String,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
    pub fields: Map<String, Json>,
    /// Video ULID.
    #[serde(rename = "correlation_id")]
    pub video_ulid: Option<String>,
    /// INTEGER id of the video in `videos`, if it is known.
    pub video_id: Option<i64>,
}

impl StoredLog {
    pub fn new(id: i64, new: NewLog, video_id: Option<i64>) -> Self {
        Self {
            id,
            ts: new.ts,
            service: new.service,
            instance: new.instance,
            level: new.level,
            target: new.target,
            message: new.message,
            fields: new.fields,
            video_ulid: new.video_ulid,
            video_id,
        }
    }
}

/// Keyset position: the last item of the previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogCursor {
    pub ts: String,
    pub id: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogFilter {
    /// Any of these services; empty = all.
    pub services: Vec<String>,
    /// Exactly `<service>@<host>`.
    pub instance: Option<String>,
    /// At least this severe (`Warn` → ERROR and WARN).
    pub level: Option<LogLevel>,
    /// `ts >= from`.
    pub from: Option<String>,
    /// `ts < to`.
    pub to: Option<String>,
    /// ASCII case-insensitive substring of message or fields.
    pub text: Option<String>,
    pub video_ulid: Option<String>,
}

impl LogFilter {
    /// In-memory counterpart of the SQL filter (same semantics, for the live channel).
    pub fn matches(&self, log: &StoredLog) -> bool {
        if !self.services.is_empty() && !self.services.contains(&log.service) {
            return false;
        }
        if self.instance.as_ref().is_some_and(|i| *i != log.instance) {
            return false;
        }
        if self.level.is_some_and(|l| log.level > l) {
            return false;
        }
        if self.from.as_ref().is_some_and(|f| log.ts < *f) {
            return false;
        }
        if self.to.as_ref().is_some_and(|t| log.ts >= *t) {
            return false;
        }
        if self.video_ulid.is_some() && self.video_ulid != log.video_ulid {
            return false;
        }
        if let Some(text) = &self.text {
            let needle = text.to_ascii_lowercase();
            let fields = Json::Object(log.fields.clone()).to_string();
            if !log.message.to_ascii_lowercase().contains(&needle)
                && !fields.to_ascii_lowercase().contains(&needle)
            {
                return false;
            }
        }
        true
    }

    fn to_where(&self, after: Option<&LogCursor>) -> Where {
        let mut w = Where::default();
        w.any_of(
            "l.service",
            self.services.iter().map(|s| Value::Text(s.clone())),
        );
        if let Some(i) = &self.instance {
            w.eq("l.instance", i.clone());
        }
        if let Some(l) = self.level {
            w.raw("l.level <= ?", [Value::Integer(l as i64)]);
        }
        if let Some(f) = &self.from {
            w.raw("l.ts >= ?", [Value::Text(f.clone())]);
        }
        if let Some(t) = &self.to {
            w.raw("l.ts < ?", [Value::Text(t.clone())]);
        }
        if let Some(v) = &self.video_ulid {
            w.eq("l.video_ulid", v.clone());
        }
        if let Some(t) = &self.text {
            w.contains_any(&["l.message", "l.fields"], t);
        }
        if let Some(c) = after {
            w.raw(
                "(l.ts < ? OR (l.ts = ? AND l.id < ?))",
                [
                    Value::Text(c.ts.clone()),
                    Value::Text(c.ts.clone()),
                    Value::Integer(c.id),
                ],
            );
        }
        w
    }
}

/// One page of a search.
#[derive(Debug, Clone, PartialEq)]
pub struct LogSlice {
    pub items: Vec<StoredLog>,
    /// Set if more rows follow: the position of the last item.
    pub next: Option<LogCursor>,
}

/// Inserts all records in one go (call it inside a transaction) and returns their ids.
pub fn insert_batch(conn: &Connection, received: &str, rows: &[NewLog]) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO logs (ts, received, service, instance, level, target, message, fields, \
         video_ulid) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    let mut ids = Vec::with_capacity(rows.len());
    for r in rows {
        stmt.execute(rusqlite::params![
            r.ts,
            received,
            r.service,
            r.instance,
            r.level as i64,
            r.target,
            r.message,
            Json::Object(r.fields.clone()).to_string(),
            r.video_ulid,
        ])?;
        ids.push(conn.last_insert_rowid());
    }
    Ok(ids)
}

/// Newest first, at most `limit` items, plus the cursor of the next page if there is one.
pub fn list(
    conn: &Connection,
    filter: &LogFilter,
    after: Option<&LogCursor>,
    limit: u32,
) -> Result<LogSlice> {
    let limit = limit.max(1);
    let w = filter.to_where(after);
    let mut params = w.params.clone();
    params.push(Value::Integer(i64::from(limit) + 1));
    let mut stmt = conn.prepare(&format!(
        "SELECT l.id, l.ts, l.service, l.instance, l.level, l.target, l.message, l.fields, \
         l.video_ulid, v.id FROM logs l LEFT JOIN videos v ON v.correlation_id = l.video_ulid\
         {} ORDER BY l.ts DESC, l.id DESC LIMIT ?",
        w.sql()
    ))?;
    let mut items = stmt
        .query_map(params_from_iter(params.iter()), |r| {
            let level: i64 = r.get(4)?;
            let fields: String = r.get(7)?;
            Ok(StoredLog {
                id: r.get(0)?,
                ts: r.get(1)?,
                service: r.get(2)?,
                instance: r.get(3)?,
                level: LogLevel::from_db(level).ok_or_else(|| {
                    rusqlite::Error::FromSqlConversionFailure(
                        4,
                        rusqlite::types::Type::Integer,
                        format!("invalid log level {level}").into(),
                    )
                })?,
                target: r.get(5)?,
                message: r.get(6)?,
                fields: serde_json::from_str(&fields).unwrap_or_default(),
                video_ulid: r.get(8)?,
                video_id: r.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let limit = limit as usize;
    let next = (items.len() > limit).then(|| {
        items.truncate(limit);
        let last = &items[limit - 1];
        LogCursor {
            ts: last.ts.clone(),
            id: last.id,
        }
    });
    Ok(LogSlice { items, next })
}

/// Deletes at most `chunk` rows and returns how many it deleted: first rows older than
/// `older_than`, once there are none rows beyond the newest `max_rows` (oldest first).
///
/// The caller repeats the call until it returns `0`; every call is its own short
/// transaction, so the single writer is never blocked for long.
pub fn prune(conn: &Connection, older_than: &str, max_rows: u64, chunk: usize) -> Result<usize> {
    let chunk = i64::try_from(chunk).unwrap_or(i64::MAX);
    let by_age = conn.execute(
        "DELETE FROM logs WHERE id IN (SELECT id FROM logs WHERE ts < ? LIMIT ?)",
        rusqlite::params![older_than, chunk],
    )?;
    if by_age > 0 {
        return Ok(by_age);
    }
    let offset = i64::try_from(max_rows).unwrap_or(i64::MAX);
    let limit_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM logs ORDER BY id DESC LIMIT 1 OFFSET ?",
            [offset],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    let Some(limit_id) = limit_id else {
        return Ok(0);
    };
    Ok(conn.execute(
        "DELETE FROM logs WHERE id IN (SELECT id FROM logs WHERE id <= ? ORDER BY id LIMIT ?)",
        rusqlite::params![limit_id, chunk],
    )?)
}

/// INTEGER video ids for the given ULIDs (unknown ones are missing in the result).
pub fn video_ids_for(conn: &Connection, ulids: &[String]) -> Result<HashMap<String, i64>> {
    let mut out = HashMap::new();
    let mut stmt = conn.prepare_cached("SELECT id FROM videos WHERE correlation_id = ?")?;
    for u in ulids {
        match stmt.query_row([u], |r| r.get::<_, i64>(0)) {
            Ok(id) => {
                out.insert(u.clone(), id);
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(out)
}

/// Number of stored records.
pub fn count(conn: &Connection) -> Result<u64> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM logs", [], |r| r.get(0))?;
    Ok(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrations::migrate;
    use crate::db::videos::{self, NewVideo, VideoStatus};

    const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrate(&mut c).unwrap();
        c
    }

    fn rec(ts: &str, service: &str, level: LogLevel, msg: &str) -> NewLog {
        NewLog {
            ts: ts.into(),
            service: service.into(),
            instance: format!("{service}@host"),
            level,
            target: "t".into(),
            message: msg.into(),
            fields: Map::new(),
            video_ulid: None,
        }
    }

    fn with_fields(mut r: NewLog, k: &str, v: Json) -> NewLog {
        r.fields.insert(k.into(), v);
        r
    }

    fn with_video(mut r: NewLog, ulid: &str) -> NewLog {
        r.video_ulid = Some(ulid.into());
        r
    }

    fn msgs(slice: &LogSlice) -> Vec<&str> {
        slice.items.iter().map(|l| l.message.as_str()).collect()
    }

    fn seed(c: &Connection) -> Vec<StoredLog> {
        let rows = vec![
            rec(
                "2026-01-01T00:00:01.000Z",
                "analyzer",
                LogLevel::Info,
                "ingest a",
            ),
            rec(
                "2026-01-01T00:00:02.000Z",
                "encoder",
                LogLevel::Error,
                "boom 100%",
            ),
            with_fields(
                rec(
                    "2026-01-01T00:00:03.000Z",
                    "encoder",
                    LogLevel::Debug,
                    "frame",
                ),
                "file",
                Json::from("A_b.mkv"),
            ),
            with_video(
                rec(
                    "2026-01-01T00:00:04.000Z",
                    "sorter",
                    LogLevel::Warn,
                    "moved",
                ),
                VID,
            ),
            rec(
                "2026-01-01T00:00:05.000Z",
                "catalog",
                LogLevel::Trace,
                "x100y",
            ),
        ];
        let ids = insert_batch(c, "2026-01-02T00:00:00.000Z", &rows).unwrap();
        rows.into_iter()
            .zip(ids)
            .map(|(r, id)| StoredLog::new(id, r, None))
            .collect()
    }

    /// Filter cases shared by the SQL filter and `LogFilter::matches`: (filter, expected
    /// messages, newest first).
    fn cases() -> Vec<(LogFilter, Vec<&'static str>)> {
        let f = LogFilter::default;
        vec![
            (
                f(),
                vec!["x100y", "moved", "frame", "boom 100%", "ingest a"],
            ),
            (
                LogFilter {
                    services: vec!["encoder".into(), "sorter".into()],
                    ..f()
                },
                vec!["moved", "frame", "boom 100%"],
            ),
            (
                LogFilter {
                    instance: Some("encoder@host".into()),
                    ..f()
                },
                vec!["frame", "boom 100%"],
            ),
            (
                LogFilter {
                    level: Some(LogLevel::Warn),
                    ..f()
                },
                vec!["moved", "boom 100%"],
            ),
            (
                LogFilter {
                    from: Some("2026-01-01T00:00:02.000Z".into()),
                    to: Some("2026-01-01T00:00:04.000Z".into()),
                    ..f()
                },
                vec!["frame", "boom 100%"],
            ),
            // `%` and `_` are literals, matching is case-insensitive and covers fields.
            (
                LogFilter {
                    text: Some("100%".into()),
                    ..f()
                },
                vec!["boom 100%"],
            ),
            (
                LogFilter {
                    text: Some("a_b".into()),
                    ..f()
                },
                vec!["frame"],
            ),
            (
                LogFilter {
                    text: Some("BOOM".into()),
                    ..f()
                },
                vec!["boom 100%"],
            ),
            (
                LogFilter {
                    video_ulid: Some(VID.into()),
                    ..f()
                },
                vec!["moved"],
            ),
            (
                LogFilter {
                    services: vec!["encoder".into()],
                    level: Some(LogLevel::Error),
                    text: Some("boom".into()),
                    ..f()
                },
                vec!["boom 100%"],
            ),
        ]
    }

    #[test]
    fn sql_filters_and_in_memory_filter_agree() {
        let c = conn();
        let stored = seed(&c);
        // Unknown video: `video_ulid` stays on the record.
        let mut stored: Vec<StoredLog> = stored;
        stored.reverse();
        for (filter, expected) in cases() {
            let sql = list(&c, &filter, None, 100).unwrap();
            assert_eq!(msgs(&sql), expected, "SQL: {filter:?}");
            let mem: Vec<&str> = stored
                .iter()
                .filter(|l| filter.matches(l))
                .map(|l| l.message.as_str())
                .collect();
            assert_eq!(mem, expected, "memory: {filter:?}");
        }
    }

    #[test]
    fn keyset_pages_have_no_gaps_with_equal_timestamps() {
        let c = conn();
        let rows: Vec<NewLog> = (0..7)
            .map(|i| {
                // Three records share each timestamp.
                let ts = format!("2026-01-01T00:00:0{}.000Z", i / 3);
                rec(&ts, "analyzer", LogLevel::Info, &format!("m{i}"))
            })
            .collect();
        insert_batch(&c, "r", &rows).unwrap();
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = list(&c, &LogFilter::default(), cursor.as_ref(), 2).unwrap();
            seen.extend(page.items.iter().map(|l| l.message.clone()));
            match page.next {
                Some(n) => cursor = Some(n),
                None => break,
            }
        }
        assert_eq!(seen, ["m6", "m5", "m4", "m3", "m2", "m1", "m0"]);
    }

    #[test]
    fn last_page_has_no_cursor() {
        let c = conn();
        seed(&c);
        let p = list(&c, &LogFilter::default(), None, 5).unwrap();
        assert_eq!(p.items.len(), 5);
        assert!(p.next.is_none());
        let p = list(&c, &LogFilter::default(), None, 4).unwrap();
        assert_eq!(p.next.unwrap().ts, "2026-01-01T00:00:02.000Z");
    }

    #[test]
    fn join_resolves_known_videos_only() {
        let c = conn();
        videos::insert(
            &c,
            &NewVideo {
                correlation_id: VID.into(),
                original_name: "a.mkv".into(),
                origin: "manual".into(),
                origin_ref: None,
                status: VideoStatus::Ingested,
                sha256_original: "x".into(),
                created_at: "2026-01-01T00:00:00.000Z".into(),
            },
        )
        .unwrap();
        let other = "01JD7W3K5Q8Z9X2M4N6P8R0T2W";
        insert_batch(
            &c,
            "r",
            &[
                with_video(
                    rec("2026-01-01T00:00:01.000Z", "a", LogLevel::Info, "known"),
                    VID,
                ),
                with_video(
                    rec("2026-01-01T00:00:02.000Z", "a", LogLevel::Info, "unknown"),
                    other,
                ),
                rec("2026-01-01T00:00:03.000Z", "a", LogLevel::Info, "none"),
            ],
        )
        .unwrap();
        let page = list(&c, &LogFilter::default(), None, 10).unwrap();
        let ids: Vec<Option<i64>> = page.items.iter().map(|l| l.video_id).collect();
        assert_eq!(ids, [None, None, Some(1)]);
        assert_eq!(page.items[1].video_ulid.as_deref(), Some(other));
        let map = video_ids_for(&c, &[VID.into(), other.into()]).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map[VID], 1);
    }

    #[test]
    fn prune_by_age_and_max_rows() {
        let c = conn();
        let rows: Vec<NewLog> = (1..=10)
            .map(|i| {
                rec(
                    &format!("2026-01-{i:02}T00:00:00.000Z"),
                    "analyzer",
                    LogLevel::Info,
                    &format!("m{i}"),
                )
            })
            .collect();
        insert_batch(&c, "r", &rows).unwrap();
        let run = |older: &str, max: u64, chunk: usize| {
            let mut total = 0;
            loop {
                let n = prune(&c, older, max, chunk).unwrap();
                if n == 0 {
                    return total;
                }
                assert!(n <= chunk);
                total += n;
            }
        };
        // Age: m1..m3 are older than the 4th.
        assert_eq!(run("2026-01-04T00:00:00.000Z", 100, 2), 3);
        assert_eq!(count(&c).unwrap(), 7);
        // Cap: exactly the newest 4 stay.
        assert_eq!(run("2000-01-01T00:00:00.000Z", 4, 2), 3);
        let page = list(&c, &LogFilter::default(), None, 100).unwrap();
        assert_eq!(msgs(&page), ["m10", "m9", "m8", "m7"]);
        // Nothing to do: empty and below the cap.
        assert_eq!(run("2000-01-01T00:00:00.000Z", 4, 2), 0);
        c.execute("DELETE FROM logs", []).unwrap();
        assert_eq!(run("2100-01-01T00:00:00.000Z", 0, 2), 0);
    }

    #[test]
    fn level_parse_is_case_insensitive() {
        assert_eq!(LogLevel::parse("warn"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("TRACE"), Some(LogLevel::Trace));
        assert_eq!(LogLevel::parse("fatal"), None);
        assert!(LogLevel::Error < LogLevel::Warn);
    }
}
