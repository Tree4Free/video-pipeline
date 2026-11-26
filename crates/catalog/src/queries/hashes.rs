//! `vp.catalog.hashes.export`: seitenweiser Export des Hash-Bestands (Design-Doc 8.1, 8.3).
//!
//! Keyset-Paging über `(video_id, frame_number)` (Primärschlüssel von `vpdq_frames`). Jede
//! Seite läuft in einer eigenen Lesetransaktion; zwischen zwei Seiten neu projizierte Frames
//! erscheinen höchstens auf späteren Seiten. Änderungen nach dem Export bekommt der Matcher
//! über Events (`vp.video.hashed`) mit.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, params};
use vp_common::generated::{
    CatalogHashesExportRequestV1, CatalogHashesExportResponseV1,
    CatalogHashesExportResponseV1ExceptionsItem, CatalogHashesExportResponseV1NextCursor,
    CatalogHashesExportResponseV1VideosItem, CatalogHashesExportResponseV1VideosItemStatus,
    FrameHash, FrameHashPdqHash, Sha256, VideoId,
};

use super::{MAX_REPLY_BYTES, QueryError};
use crate::db::{duplicates, videos};

/// Größtes erlaubtes `max_frames` (Schema).
pub const MAX_FRAMES_LIMIT: u64 = 40_000;

/// Status, die ohne `include_inactive` nicht exportiert werden.
const INACTIVE: &str = "('REPLACED', 'DISCARDED', 'REJECTED')";

pub fn encode_cursor(video_id: i64, frame_number: i64) -> String {
    URL_SAFE_NO_PAD.encode(format!("v{video_id}:f{frame_number}"))
}

pub fn decode_cursor(cursor: &str) -> Result<(i64, i64), QueryError> {
    let bad = || QueryError::BadRequest("invalid cursor".into());
    let raw = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| bad())?;
    let text = std::str::from_utf8(&raw).map_err(|_| bad())?;
    let (v, f) = text
        .strip_prefix('v')
        .and_then(|t| t.split_once(":f"))
        .ok_or_else(bad)?;
    let (v, f) = (
        v.parse::<i64>().map_err(|_| bad())?,
        f.parse::<i64>().map_err(|_| bad())?,
    );
    Ok((v, f))
}

struct Row {
    video_id: i64,
    correlation_id: String,
    sha256: String,
    status: String,
    frame: FrameHash,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn internal<E: std::fmt::Display>(e: E) -> QueryError {
    QueryError::Internal(e.to_string())
}

fn fetch(
    conn: &Connection,
    after: (i64, i64),
    include_inactive: bool,
    limit: u64,
) -> Result<Vec<Row>, QueryError> {
    let filter = if include_inactive {
        String::new()
    } else {
        format!("v.status NOT IN {INACTIVE} AND ")
    };
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT f.video_id, v.correlation_id, v.sha256_original, v.status, f.frame_number,
                    f.timestamp_s, f.quality, f.pdq_hash
             FROM vpdq_frames f JOIN videos v ON v.id = f.video_id
             WHERE {filter}(f.video_id, f.frame_number) > (?1, ?2)
             ORDER BY f.video_id, f.frame_number LIMIT ?3"
        ))
        .map_err(internal)?;
    let mut rows = stmt
        .query(params![after.0, after.1, limit as i64])
        .map_err(internal)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(internal)? {
        let hash: Vec<u8> = r.get(7).map_err(internal)?;
        let frame_number: i64 = r.get(4).map_err(internal)?;
        out.push(Row {
            video_id: r.get(0).map_err(internal)?,
            correlation_id: r.get(1).map_err(internal)?,
            sha256: r.get(2).map_err(internal)?,
            status: r.get(3).map_err(internal)?,
            frame: FrameHash {
                frame_number: u64::try_from(frame_number).map_err(internal)?,
                pdq_hash: FrameHashPdqHash::try_from(hex(&hash).as_str()).map_err(internal)?,
                quality: r.get(6).map_err(internal)?,
                timestamp_s: r.get(5).map_err(internal)?,
            },
        });
    }
    Ok(out)
}

fn exceptions(
    conn: &Connection,
) -> Result<Vec<CatalogHashesExportResponseV1ExceptionsItem>, QueryError> {
    let ulid = |id: i64| -> Result<Option<VideoId>, QueryError> {
        Ok(videos::get(conn, id)
            .map_err(internal)?
            .and_then(|v| v.correlation_id.parse().ok().map(VideoId)))
    };
    let mut out = Vec::new();
    for (a, b) in duplicates::list_exceptions(conn).map_err(internal)? {
        if let (Some(a), Some(b)) = (ulid(a)?, ulid(b)?) {
            out.push(CatalogHashesExportResponseV1ExceptionsItem { a, b });
        }
    }
    Ok(out)
}

fn total_videos(conn: &Connection, include_inactive: bool) -> Result<u64, QueryError> {
    let filter = if include_inactive {
        String::new()
    } else {
        format!("v.status NOT IN {INACTIVE} AND ")
    };
    let n: i64 = conn
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM videos v
                 WHERE {filter}EXISTS (SELECT 1 FROM vpdq_frames f WHERE f.video_id = v.id)"
            ),
            [],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(n as u64)
}

/// Baut eine Seite mit höchstens `limit` Frames.
fn page(
    conn: &Connection,
    after: (i64, i64),
    first: bool,
    include_inactive: bool,
    limit: u64,
) -> Result<CatalogHashesExportResponseV1, QueryError> {
    let mut rows = fetch(conn, after, include_inactive, limit + 1)?;
    let has_more = rows.len() as u64 > limit;
    let extra_video = if has_more {
        rows.pop().map(|r| r.video_id)
    } else {
        None
    };
    let last = rows.last().map(|r| (r.video_id, r.frame.frame_number));
    let mut videos_out: Vec<CatalogHashesExportResponseV1VideosItem> = Vec::new();
    let mut current = None;
    for row in rows {
        if current != Some(row.video_id) {
            current = Some(row.video_id);
            videos_out.push(CatalogHashesExportResponseV1VideosItem {
                complete: true,
                frames: Vec::new(),
                sha256: Sha256::try_from(row.sha256.as_str()).map_err(internal)?,
                status: CatalogHashesExportResponseV1VideosItemStatus::try_from(row.status)
                    .map_err(internal)?,
                video_id: VideoId(row.correlation_id.parse().map_err(internal)?),
            });
        }
        if let Some(v) = videos_out.last_mut() {
            v.frames.push(row.frame);
        }
    }
    if let (Some(extra), Some((last_video, _))) = (extra_video, last)
        && extra == last_video
        && let Some(v) = videos_out.last_mut()
    {
        v.complete = false;
    }
    let next_cursor = match (has_more, last) {
        (true, Some((v, f))) => Some(
            CatalogHashesExportResponseV1NextCursor::try_from(encode_cursor(v, f as i64))
                .map_err(internal)?,
        ),
        _ => None,
    };
    Ok(CatalogHashesExportResponseV1 {
        exceptions: if first { exceptions(conn)? } else { Vec::new() },
        next_cursor,
        total_videos: if first {
            Some(total_videos(conn, include_inactive)?)
        } else {
            None
        },
        videos: videos_out,
    })
}

/// Liefert eine Seite des Hash-Bestands, deren JSON kleiner als `max_reply_bytes` ist.
/// Ist die Seite zu groß, wird `max_frames` halbiert und neu abgefragt.
pub fn hashes_export_with_limit(
    conn: &Connection,
    req: &CatalogHashesExportRequestV1,
    max_reply_bytes: usize,
) -> Result<CatalogHashesExportResponseV1, QueryError> {
    let max = req.max_frames.get();
    if max > MAX_FRAMES_LIMIT {
        return Err(QueryError::BadRequest(format!(
            "max_frames must be between 1 and {MAX_FRAMES_LIMIT}"
        )));
    }
    let after = match &req.cursor {
        Some(c) => decode_cursor(c)?,
        None => (0, -1),
    };
    let mut limit = max;
    loop {
        // Eigene Lesetransaktion je Seite: ein konsistenter Schnappschuss.
        conn.execute_batch("BEGIN").map_err(internal)?;
        let res = page(
            conn,
            after,
            req.cursor.is_none(),
            req.include_inactive,
            limit,
        );
        let _ = conn.execute_batch("COMMIT");
        let resp = res?;
        let size = serde_json::to_vec(&resp).map_err(internal)?.len();
        if size < max_reply_bytes {
            return Ok(resp);
        }
        if limit <= 1 {
            return Err(QueryError::Internal("reply too large".into()));
        }
        limit /= 2;
    }
}

pub fn hashes_export(
    conn: &Connection,
    req: &CatalogHashesExportRequestV1,
) -> Result<CatalogHashesExportResponseV1, QueryError> {
    hashes_export_with_limit(conn, req, MAX_REPLY_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::frames::{self, PDQ_HASH_LEN, VpdqFrame};
    use crate::db::testutil;
    use crate::db::videos::{NewVideo, VideoStatus};

    pub(crate) fn add_video(conn: &Connection, n: u64, status: VideoStatus) -> i64 {
        videos::insert(
            conn,
            &NewVideo {
                correlation_id: ulid::Ulid::from(n as u128 + 1).to_string(),
                original_name: format!("v{n}.mkv"),
                origin: "manual".into(),
                origin_ref: None,
                status,
                sha256_original: format!("{n:064x}"),
                created_at: "2026-01-01T00:00:00.000Z".into(),
            },
        )
        .unwrap()
    }

    pub(crate) fn add_frames(conn: &Connection, video: i64, count: i64) {
        let list: Vec<_> = (0..count)
            .map(|n| VpdqFrame {
                frame_number: n,
                timestamp_s: n as f64,
                quality: 90,
                pdq_hash: [(video as u8).wrapping_add(n as u8); PDQ_HASH_LEN],
            })
            .collect();
        frames::insert_many(conn, video, &list).unwrap();
    }

    fn req(cursor: Option<&str>, max: u64) -> CatalogHashesExportRequestV1 {
        serde_json::from_value(serde_json::json!({
            "cursor": cursor, "max_frames": max
        }))
        .unwrap()
    }

    #[test]
    fn cursor_roundtrip() {
        assert_eq!(decode_cursor(&encode_cursor(7, 42)).unwrap(), (7, 42));
    }

    #[test]
    fn invalid_cursor_400() {
        for bad in [
            "!!!",
            &URL_SAFE_NO_PAD.encode("x1:f2"),
            &URL_SAFE_NO_PAD.encode("v1:fx"),
        ] {
            let e = hashes_export(&testutil::conn(), &req(Some(bad), 10)).unwrap_err();
            assert_eq!(e.code(), 400, "{bad}");
        }
    }

    #[test]
    fn max_frames_bounds() {
        let conn = testutil::conn();
        assert_eq!(
            hashes_export(&conn, &req(None, 40_001)).unwrap_err().code(),
            400
        );
        assert!(hashes_export(&conn, &req(None, 40_000)).is_ok());
        // 0 scheitert schon beim Deserialisieren (NonZeroU64).
        assert!(
            serde_json::from_value::<CatalogHashesExportRequestV1>(
                serde_json::json!({"max_frames": 0})
            )
            .is_err()
        );
    }

    #[test]
    fn page_splits_video_incomplete() {
        let conn = testutil::conn();
        let a = add_video(&conn, 1, VideoStatus::Hashed);
        let b = add_video(&conn, 2, VideoStatus::Hashed);
        add_frames(&conn, a, 3);
        add_frames(&conn, b, 3);
        let p1 = hashes_export(&conn, &req(None, 4)).unwrap();
        assert_eq!(p1.videos.len(), 2);
        assert!(p1.videos[0].complete);
        assert!(!p1.videos[1].complete);
        assert_eq!(p1.videos[1].frames.len(), 1);
        let c = p1.next_cursor.unwrap();
        let p2 = hashes_export(&conn, &req(Some(&c), 4)).unwrap();
        assert_eq!(p2.videos.len(), 1);
        assert_eq!(p2.videos[0].frames[0].frame_number, 1);
        assert!(p2.videos[0].complete);
    }

    #[test]
    fn last_page_null_cursor() {
        let conn = testutil::conn();
        let a = add_video(&conn, 1, VideoStatus::Hashed);
        add_frames(&conn, a, 3);
        let p = hashes_export(&conn, &req(None, 3)).unwrap();
        assert!(p.next_cursor.is_none());
        assert!(p.videos[0].complete);
        assert_eq!(p.total_videos, Some(1));
    }

    #[test]
    fn exceptions_only_first_page() {
        let conn = testutil::conn();
        let a = add_video(&conn, 1, VideoStatus::Hashed);
        let b = add_video(&conn, 2, VideoStatus::Hashed);
        add_frames(&conn, a, 2);
        add_frames(&conn, b, 2);
        duplicates::add_exception(&conn, a, b).unwrap();
        let p1 = hashes_export(&conn, &req(None, 2)).unwrap();
        assert_eq!(p1.exceptions.len(), 1);
        assert_eq!(p1.total_videos, Some(2));
        let p2 = hashes_export(&conn, &req(Some(&p1.next_cursor.unwrap()), 2)).unwrap();
        assert!(p2.exceptions.is_empty());
        assert_eq!(p2.total_videos, None);
    }

    #[test]
    fn inactive_filtered_unless_requested() {
        let conn = testutil::conn();
        for (n, s) in [
            (1, VideoStatus::Hashed),
            (2, VideoStatus::Replaced),
            (3, VideoStatus::Discarded),
            (4, VideoStatus::Rejected),
        ] {
            let id = add_video(&conn, n, s);
            add_frames(&conn, id, 1);
        }
        let p = hashes_export(&conn, &req(None, 100)).unwrap();
        assert_eq!(p.videos.len(), 1);
        let all: CatalogHashesExportRequestV1 =
            serde_json::from_value(serde_json::json!({"include_inactive": true})).unwrap();
        assert_eq!(hashes_export(&conn, &all).unwrap().videos.len(), 4);
    }

    #[test]
    fn videos_without_frames_are_skipped() {
        let conn = testutil::conn();
        add_video(&conn, 1, VideoStatus::Hashed);
        let p = hashes_export(&conn, &req(None, 10)).unwrap();
        assert!(p.videos.is_empty());
        assert_eq!(p.total_videos, Some(0));
    }

    #[test]
    fn reply_size_guard_halves_page() {
        let conn = testutil::conn();
        let a = add_video(&conn, 1, VideoStatus::Hashed);
        add_frames(&conn, a, 100);
        let full = serde_json::to_vec(&hashes_export(&conn, &req(None, 100)).unwrap())
            .unwrap()
            .len();
        let p = hashes_export_with_limit(&conn, &req(None, 100), full / 3).unwrap();
        let n = p.videos[0].frames.len();
        assert!(n < 100 && n > 0, "{n}");
        assert!(p.next_cursor.is_some());
        assert!(serde_json::to_vec(&p).unwrap().len() < full / 3);
        // Selbst ein einzelner Frame passt nicht: Fehler statt Endlosschleife.
        assert_eq!(
            hashes_export_with_limit(&conn, &req(None, 100), 10)
                .unwrap_err()
                .code(),
            500
        );
    }

    #[test]
    fn query_uses_primary_key() {
        let conn = testutil::conn();
        let plan: Vec<String> = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT f.video_id FROM vpdq_frames f JOIN videos v ON v.id = f.video_id
                 WHERE v.status NOT IN ('REPLACED') AND (f.video_id, f.frame_number) > (?1, ?2)
                 ORDER BY f.video_id, f.frame_number LIMIT 10",
            )
            .unwrap()
            .query_map([0, -1], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let joined = plan.join(" | ");
        assert!(!joined.contains("USE TEMP B-TREE"), "{joined}");
        assert!(joined.contains("PRIMARY KEY"), "{joined}");
    }
}
