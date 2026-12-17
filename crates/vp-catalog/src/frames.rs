//! vPDQ frame hashes of videos.

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use vp_core::VideoId;

use crate::{DbError, time, videos::VideoStatus};

/// One stored frame hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub frame_number: i64,
    pub timestamp_s: f64,
    pub quality: u8,
    pub hash: [u8; 32],
}

/// Replaces the frames of a video and records the profile; sets the status `HASHED`.
pub fn store(
    conn: &mut Connection,
    video_id: VideoId,
    profile_id: &str,
    frames: &[Frame],
) -> Result<(), DbError> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM vpdq_frames WHERE video_id = ?1", [video_id.0])?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO vpdq_frames (video_id, frame_number, timestamp_s, quality, pdq_hash) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for f in frames {
            stmt.execute(params![
                video_id.0,
                f.frame_number,
                f.timestamp_s,
                f.quality,
                &f.hash[..]
            ])?;
        }
    }
    let now = time::now();
    let changed = tx.execute(
        "UPDATE videos SET hash_profile = ?2, frame_count = ?3, hashed_at = ?4, matched_at = NULL, \
         status = CASE WHEN status IN ('INGESTED', 'IMPORTED', 'PROBED') THEN ?5 ELSE status END, \
         updated_at = ?4 WHERE id = ?1",
        params![
            video_id.0,
            profile_id,
            frames.len() as i64,
            now,
            VideoStatus::Hashed.as_str()
        ],
    )?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("video {video_id}")));
    }
    tx.commit()?;
    Ok(())
}

/// Frames of a video in order.
pub fn load(conn: &Connection, video_id: VideoId) -> Result<Vec<Frame>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT frame_number, timestamp_s, quality, pdq_hash FROM vpdq_frames \
         WHERE video_id = ?1 ORDER BY frame_number",
    )?;
    let rows = stmt.query_map([video_id.0], |r| {
        let blob: Vec<u8> = r.get(3)?;
        let hash: [u8; 32] = blob.try_into().map_err(|_| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Blob,
                "PDQ hash is not 32 bytes".into(),
            )
        })?;
        Ok(Frame {
            frame_number: r.get(0)?,
            timestamp_s: r.get(1)?,
            quality: r.get(2)?,
            hash,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A video whose frames belong in the duplicate index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedVideo {
    pub id: VideoId,
    pub sha256: String,
}

/// Statuses of videos that stay in the duplicate index once they have been matched.
const INDEXED_STATUSES: &str = "'HASHED', 'DUPLICATE', 'STORED', 'UNORGANIZED'";

/// Videos that have been matched with the frames of `profile_id`, in id order.
pub fn indexed_videos(conn: &Connection, profile_id: &str) -> Result<Vec<IndexedVideo>, DbError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, sha256 FROM videos WHERE matched_at IS NOT NULL AND hash_profile = ?1 \
         AND sha256 IS NOT NULL AND status IN ({INDEXED_STATUSES}) ORDER BY id"
    ))?;
    let rows = stmt.query_map([profile_id], |r| {
        Ok(IndexedVideo {
            id: VideoId(r.get(0)?),
            sha256: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use crate::videos::{self, NewVideo, Origin};

    #[test]
    fn store_replaces_frames_and_sets_status() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Import,
                    original_name: "a".into(),
                    inbox_relpath: None,
                    path: None,
                },
            )?;
            let f = |n: i64, b: u8| Frame {
                frame_number: n,
                timestamp_s: n as f64 / 2.0,
                quality: 90,
                hash: [b; 32],
            };
            store(c, id, "p1", &[f(0, 1), f(2, 2), f(4, 3)])?;
            store(c, id, "p1", &[f(0, 7), f(2, 8)])?;
            let frames = load(c, id)?;
            assert_eq!(frames, vec![f(0, 7), f(2, 8)]);
            let v = videos::get(c, id)?;
            assert_eq!(v.status, VideoStatus::Hashed);
            assert_eq!(v.hash_profile.as_deref(), Some("p1"));
            assert_eq!(v.frame_count, Some(2));
            // A stored video keeps its status when it is re-hashed.
            videos::set_status(c, id, VideoStatus::Stored)?;
            store(c, id, "p2", &[f(0, 1)])?;
            assert_eq!(videos::get(c, id)?.status, VideoStatus::Stored);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn indexed_frames_need_a_match_and_the_profile() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "a".into(),
                    inbox_relpath: None,
                    path: None,
                },
            )?;
            c.execute("UPDATE videos SET sha256 = 'ab' WHERE id = ?1", [id.0])?;
            let f = |n: i64| Frame {
                frame_number: n,
                timestamp_s: n as f64,
                quality: 80,
                hash: [n as u8; 32],
            };
            store(c, id, "p1", &[f(0), f(1)])?;
            assert!(indexed_videos(c, "p1")?.is_empty());
            videos::set_matched(c, id)?;
            assert_eq!(
                indexed_videos(c, "p1")?,
                vec![IndexedVideo {
                    id,
                    sha256: "ab".into()
                }]
            );
            assert!(indexed_videos(c, "p2")?.is_empty());
            // Re-hashing clears the match.
            store(c, id, "p1", &[f(0)])?;
            assert!(indexed_videos(c, "p1")?.is_empty());
            Ok(())
        })
        .unwrap();
    }
}
