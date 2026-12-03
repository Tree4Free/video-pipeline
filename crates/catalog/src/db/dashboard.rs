//! Kennzahlen für das Dashboard (reine Leseabfragen; Zeitgrenzen im Format von
//! [`super::now_rfc3339`], damit Textvergleiche chronologisch sind).

use rusqlite::Connection;

use super::Result;
use super::videos::{EncodeStatus, VideoStatus};

/// Endzustände – alles andere zählt als Warteschlange. `UNORGANIZED` wartet auf den Nutzer,
/// nicht auf eine Stufe (eigener Zähler in [`open_counts`]).
const TERMINAL: [VideoStatus; 5] = [
    VideoStatus::Stored,
    VideoStatus::Unorganized,
    VideoStatus::Discarded,
    VideoStatus::Rejected,
    VideoStatus::Replaced,
];

/// Anzahl Videos je Zwischenzustand samt ältester Statusänderung.
pub fn queues(conn: &Connection) -> Result<Vec<(VideoStatus, u64, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT status, COUNT(*), MIN(updated_at) FROM videos GROUP BY status ORDER BY status",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, VideoStatus>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(s, _, _)| !TERMINAL.contains(s))
        .collect())
}

/// Encode queue (`encode_status` `QUEUED`/`ENCODING`): count and oldest `updated_at`, separate
/// from the sort queue ([`queues`]: `SORT_QUEUED`).
pub fn encode_queues(conn: &Connection) -> Result<Vec<(EncodeStatus, u64, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT encode_status, COUNT(*), MIN(updated_at) FROM videos
         WHERE encode_status IN ('QUEUED', 'ENCODING') GROUP BY encode_status
         ORDER BY encode_status",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, EncodeStatus>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Throughput {
    pub videos_stored: u64,
    pub bytes_in: u64,
    pub seconds_encoded: f64,
}

/// Durchsatz seit `from` (inklusive): abgelegte Videos (`sort.completed`), deren
/// Quellgröße und die Encode-Dauer aus `verify.completed`.
pub fn throughput(conn: &Connection, from: &str) -> Result<Throughput> {
    let (stored, bytes): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(v.src_size_bytes), 0)
         FROM events e LEFT JOIN videos v ON v.correlation_id = e.correlation_id
         WHERE e.type = 'sort.completed' AND e.time >= ?1",
        [from],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let seconds: f64 = conn.query_row(
        "SELECT COALESCE(SUM(json_extract(data, '$.encode_seconds')), 0.0)
         FROM events WHERE type = 'verify.completed' AND time >= ?1",
        [from],
        |r| r.get(0),
    )?;
    Ok(Throughput {
        videos_stored: stored as u64,
        bytes_in: bytes.max(0) as u64,
        seconds_encoded: seconds.max(0.0),
    })
}

/// Summe `src_size_bytes − size_bytes` über abgelegte Videos (`STORED`/`UNORGANIZED`) mit beiden Werten
/// (negative Einzelwerte zählen mit).
pub fn storage_saved_bytes(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(src_size_bytes - size_bytes), 0) FROM videos
         WHERE status IN ('STORED', 'UNORGANIZED') AND src_size_bytes IS NOT NULL AND size_bytes IS NOT NULL",
        [],
        |r| r.get(0),
    )?)
}

/// Abgewiesene / (abgewiesene + abgelegte) Videos seit `from`; `0` ohne Vorgänge.
pub fn error_rate(conn: &Connection, from: &str) -> Result<f64> {
    let (rejected, stored): (i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(type = 'video.rejected'), 0), COALESCE(SUM(type = 'sort.completed'), 0)
         FROM events WHERE type IN ('video.rejected', 'sort.completed') AND time >= ?1",
        [from],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let total = rejected + stored;
    Ok(if total == 0 {
        0.0
    } else {
        rejected as f64 / total as f64
    })
}

/// `(offene Duplikate, offene Rejects, unsortierte Videos)`.
pub fn open_counts(conn: &Connection) -> Result<(u64, u64, u64)> {
    let count =
        |sql: &str| -> Result<u64> { Ok(conn.query_row(sql, [], |r| r.get::<_, i64>(0))? as u64) };
    Ok((
        count("SELECT COUNT(*) FROM duplicates WHERE status = 'OPEN'")?,
        count("SELECT COUNT(*) FROM rejects WHERE resolved IS NULL")?,
        count("SELECT COUNT(*) FROM videos WHERE status = 'UNORGANIZED'")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::events::{self, EventRecord};
    use crate::db::testutil;
    use crate::db::videos::{self, MediaInfo, tests::add};

    fn event(id: &str, ty: &str, corr: &str, time: &str, data: &str) -> EventRecord {
        EventRecord {
            id: id.into(),
            r#type: ty.into(),
            version: 1,
            source: "x@h".into(),
            time: time.into(),
            subject: None,
            correlation_id: Some(corr.into()),
            causation_id: None,
            data: data.into(),
        }
    }

    fn sizes(conn: &Connection, id: i64, src: i64, out: Option<i64>) {
        let m = MediaInfo {
            size_bytes: Some(src),
            ..Default::default()
        };
        videos::set_source_info(conn, id, &m, None, None, "t").unwrap();
        if let Some(o) = out {
            let r = MediaInfo {
                size_bytes: Some(o),
                ..Default::default()
            };
            let e = videos::EncodeInfo::default();
            videos::set_encode_result(conn, id, &r, &e, "t").unwrap();
        }
    }

    #[test]
    fn queues_counts_and_oldest() {
        let conn = testutil::conn();
        let a = add(&conn, "a");
        let b = add(&conn, "b");
        let c = add(&conn, "c");
        videos::set_status(
            &conn,
            a,
            VideoStatus::Encoding,
            "2026-01-02T00:00:00.000Z",
            None,
        )
        .unwrap();
        videos::set_status(
            &conn,
            b,
            VideoStatus::Encoding,
            "2026-01-01T00:00:00.000Z",
            None,
        )
        .unwrap();
        videos::set_status(
            &conn,
            c,
            VideoStatus::Stored,
            "2026-01-01T00:00:00.000Z",
            None,
        )
        .unwrap();
        let q = queues(&conn).unwrap();
        assert_eq!(
            q,
            [(
                VideoStatus::Encoding,
                2,
                Some("2026-01-01T00:00:00.000Z".into())
            )]
        );
    }

    #[test]
    fn queues_list_sort_queue_and_skip_unorganized() {
        let conn = testutil::conn();
        let (a, b, c) = (add(&conn, "a"), add(&conn, "b"), add(&conn, "c"));
        for (id, s) in [
            (a, VideoStatus::SortQueued),
            (b, VideoStatus::SortQueued),
            (c, VideoStatus::Unorganized),
        ] {
            videos::set_status(&conn, id, s, "2026-01-01T00:00:00.000Z", None).unwrap();
        }
        let q = queues(&conn).unwrap();
        assert_eq!(
            q,
            [(
                VideoStatus::SortQueued,
                2,
                Some("2026-01-01T00:00:00.000Z".into())
            )]
        );
    }

    #[test]
    fn encode_queues_count_queued_and_encoding_separately() {
        let conn = testutil::conn();
        assert!(encode_queues(&conn).unwrap().is_empty());
        let ids: Vec<i64> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|c| add(&conn, c))
            .collect();
        let cases = [
            (ids[0], EncodeStatus::Queued, "2026-01-02T00:00:00.000Z"),
            (ids[1], EncodeStatus::Queued, "2026-01-01T00:00:00.000Z"),
            (ids[2], EncodeStatus::Encoding, "2026-01-03T00:00:00.000Z"),
            (ids[3], EncodeStatus::Done, "2026-01-01T00:00:00.000Z"),
            (ids[4], EncodeStatus::Failed, "2026-01-01T00:00:00.000Z"),
        ];
        for (id, s, at) in cases {
            videos::set_encode_status(&conn, id, s, None, at, None).unwrap();
        }
        assert_eq!(
            encode_queues(&conn).unwrap(),
            [
                (
                    EncodeStatus::Encoding,
                    1,
                    Some("2026-01-03T00:00:00.000Z".into())
                ),
                (
                    EncodeStatus::Queued,
                    2,
                    Some("2026-01-01T00:00:00.000Z".into())
                ),
            ]
        );
    }

    #[test]
    fn throughput_respects_window() {
        let conn = testutil::conn();
        let a = add(&conn, "a");
        let b = add(&conn, "b");
        sizes(&conn, a, 1000, None);
        sizes(&conn, b, 500, None);
        let ev = [
            event("1", "sort.completed", "a", "2026-01-01T10:00:00.000Z", "{}"),
            event("2", "sort.completed", "b", "2026-01-01T05:00:00.000Z", "{}"),
            event(
                "3",
                "verify.completed",
                "a",
                "2026-01-01T09:00:00.000Z",
                r#"{"encode_seconds":120.5}"#,
            ),
            event(
                "4",
                "verify.completed",
                "b",
                "2026-01-01T04:00:00.000Z",
                r#"{"encode_seconds":60}"#,
            ),
        ];
        for e in &ev {
            events::insert(&conn, e).unwrap();
        }
        let t = throughput(&conn, "2026-01-01T06:00:00.000Z").unwrap();
        assert_eq!(
            t,
            Throughput {
                videos_stored: 1,
                bytes_in: 1000,
                seconds_encoded: 120.5
            }
        );
        let all = throughput(&conn, "2026-01-01T00:00:00.000Z").unwrap();
        assert_eq!((all.videos_stored, all.bytes_in), (2, 1500));
        assert_eq!(all.seconds_encoded, 180.5);
        let none = throughput(&conn, "2027-01-01T00:00:00.000Z").unwrap();
        assert_eq!(none, Throughput::default());
    }

    #[test]
    fn storage_saved_sums_stored_and_unorganized() {
        let conn = testutil::conn();
        let (a, b, c, d) = (
            add(&conn, "a"),
            add(&conn, "b"),
            add(&conn, "c"),
            add(&conn, "d"),
        );
        sizes(&conn, a, 1000, Some(400));
        sizes(&conn, b, 100, Some(150)); // negativ zählt mit
        sizes(&conn, c, 900, Some(100)); // nicht STORED
        sizes(&conn, d, 900, None); // ohne Ergebnisgröße
        for id in [a, b] {
            videos::set_status(&conn, id, VideoStatus::Stored, "t", None).unwrap();
        }
        videos::set_status(&conn, d, VideoStatus::Unorganized, "t", None).unwrap();
        assert_eq!(storage_saved_bytes(&conn).unwrap(), 600 - 50);
        // UNORGANIZED counts as stored.
        sizes(&conn, d, 900, Some(300));
        assert_eq!(storage_saved_bytes(&conn).unwrap(), 600 - 50 + 600);
    }

    #[test]
    fn error_rate_zero_when_empty() {
        let conn = testutil::conn();
        assert_eq!(error_rate(&conn, "2026-01-01T00:00:00.000Z").unwrap(), 0.0);
        for (i, ty) in [
            "video.rejected",
            "sort.completed",
            "sort.completed",
            "sort.completed",
        ]
        .into_iter()
        .enumerate()
        {
            events::insert(
                &conn,
                &event(&i.to_string(), ty, "c", "2026-01-02T00:00:00.000Z", "{}"),
            )
            .unwrap();
        }
        events::insert(
            &conn,
            &event(
                "old",
                "video.rejected",
                "c",
                "2025-01-01T00:00:00.000Z",
                "{}",
            ),
        )
        .unwrap();
        assert_eq!(error_rate(&conn, "2026-01-01T00:00:00.000Z").unwrap(), 0.25);
    }

    #[test]
    fn open_counts() {
        use crate::db::duplicates::{self, NewDuplicate};
        use crate::db::rejects::{self, NewReject};
        let conn = testutil::conn();
        let (a, b) = (add(&conn, "a"), add(&conn, "b"));
        videos::set_status(&conn, a, VideoStatus::Unorganized, "t", None).unwrap();
        duplicates::insert(
            &conn,
            &NewDuplicate {
                video_id: a,
                existing_id: b,
                match_type: "exact".into(),
                query_match_pct: None,
                target_match_pct: None,
                new_is_better: None,
                comparison: None,
                thresholds: None,
            },
        )
        .unwrap();
        for _ in 0..2 {
            rejects::insert(
                &conn,
                &NewReject {
                    video_id: None,
                    file_path: "x".into(),
                    reason_code: "MANUAL".into(),
                    reason_detail: None,
                    service: "analyzer".into(),
                    event_id: None,
                    created_at: "t".into(),
                },
            )
            .unwrap();
        }
        assert_eq!(super::open_counts(&conn).unwrap(), (1, 2, 1));
    }
}
