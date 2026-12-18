//! File moves that are recorded in the catalog: rejecting a video and moving files to the
//! trash. Both move the file first and then write the rows, so a crash in between leaves the
//! file in its new place and the handler, which runs again, finds the target state.

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use vp_core::VideoId;
use vp_core::events::{EventKind, RejectReason};
use vp_core::files::{self, FileError};
use vp_core::paths::{LogicalPath, StorageRoot};

use crate::videos::{self, VideoStatus};
use crate::{DbError, time};

/// Errors of recorded file moves.
#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    File(#[from] FileError),
}

impl From<rusqlite::Error> for MoveError {
    fn from(e: rusqlite::Error) -> Self {
        MoveError::Db(e.into())
    }
}

/// Why a file is in the trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrashKind {
    /// A duplicate that was discarded.
    Duplicate,
    /// A library video that was replaced by a better copy.
    Replaced,
    /// A rejected file that was thrown away.
    Reject,
    /// The original of a video that was remuxed to MP4.
    RemuxOriginal,
    /// Removed in the UI.
    Manual,
}

impl TrashKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TrashKind::Duplicate => "duplicate",
            TrashKind::Replaced => "replaced",
            TrashKind::Reject => "reject",
            TrashKind::RemuxOriginal => "remux_original",
            TrashKind::Manual => "manual",
        }
    }
}

/// Moves a file to `trash/<video id>/<name>` (a free name) and records it. Returns the trash
/// path.
pub fn trash_file(
    conn: &Connection,
    storage: &StorageRoot,
    video_id: Option<VideoId>,
    kind: TrashKind,
    path: &LogicalPath,
) -> Result<LogicalPath, MoveError> {
    let folder = video_id.map_or_else(|| "manual".to_owned(), |v| v.0.to_string());
    let wanted = LogicalPath::from_segments(["trash", folder.as_str(), path.file_name()])
        .map_err(FileError::from)?;
    let target = files::free_target(storage, &wanted)?;
    let size = std::fs::metadata(storage.to_physical(path))
        .ok()
        .map(|m| m.len() as i64);
    files::move_file(storage, path, &target)?;
    conn.execute(
        "INSERT INTO trash (video_id, kind, original_path, trash_path, size_bytes, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            video_id.map(|v| v.0),
            kind.as_str(),
            path.as_str(),
            target.as_str(),
            size,
            time::now()
        ],
    )?;
    Ok(target)
}

/// Rejects a video: moves its file to `rejected/<id>/`, records the reason and sets the
/// status `REJECTED`. Returns the event to publish, or `None` if the video was already
/// rejected (idempotent).
pub fn reject_video(
    conn: &mut Connection,
    storage: &StorageRoot,
    video_id: VideoId,
    reason: RejectReason,
    detail: &str,
) -> Result<Option<EventKind>, MoveError> {
    let video = videos::get(conn, video_id)?;
    if video.status == VideoStatus::Rejected {
        return Ok(None);
    }
    let mut path = video.path.clone();
    if let Some(current) = &video.path
        && current.segments().next() != Some("rejected")
        && storage.to_physical(current).exists()
    {
        let wanted = LogicalPath::from_segments([
            "rejected",
            video_id.0.to_string().as_str(),
            current.file_name(),
        ])
        .map_err(FileError::from)?;
        let target = files::free_target(storage, &wanted)?;
        files::move_file(storage, current, &target)?;
        path = Some(target);
    }
    let tx = conn.transaction()?;
    videos::set_path(&tx, video_id, path.as_ref())?;
    videos::set_status(&tx, video_id, VideoStatus::Rejected)?;
    tx.execute(
        "INSERT INTO rejects (video_id, reason, detail, path, status, created_at) \
         VALUES (?1, ?2, ?3, ?4, 'OPEN', ?5)",
        params![
            video_id.0,
            reason.as_str(),
            detail,
            path.as_ref().map(LogicalPath::as_str),
            time::now()
        ],
    )?;
    tx.commit()?;
    Ok(Some(EventKind::VideoRejected {
        reason,
        detail: detail.to_owned(),
    }))
}

/// An open reject.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reject {
    pub id: i64,
    pub video_id: Option<VideoId>,
    pub reason: String,
    pub detail: Option<String>,
    pub path: Option<String>,
    pub created_at: String,
}

/// Open rejects, newest first.
pub fn open_rejects(conn: &Connection) -> Result<Vec<Reject>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, video_id, reason, detail, path, created_at FROM rejects \
         WHERE status = 'OPEN' ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Reject {
            id: r.get(0)?,
            video_id: r.get::<_, Option<i64>>(1)?.map(VideoId),
            reason: r.get(2)?,
            detail: r.get(3)?,
            path: r.get(4)?,
            created_at: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Moves a rejected file back into the inbox (under its original name) so it is ingested
/// again as a new video. Returns the inbox path.
pub fn retry_reject(
    conn: &Connection,
    storage: &StorageRoot,
    video_id: VideoId,
) -> Result<LogicalPath, MoveError> {
    let video = videos::get(conn, video_id)?;
    let path = rejected_path(&video)?;
    let wanted = LogicalPath::from_segments(["inbox", video.original_name.as_str()])
        .map_err(FileError::from)?;
    let target = files::free_target(storage, &wanted)?;
    files::move_file(storage, &path, &target)?;
    videos::set_path(conn, video_id, None)?;
    conn.execute(
        "UPDATE rejects SET status = 'RETRIED', resolved_at = ?2 WHERE video_id = ?1 \
         AND status = 'OPEN'",
        params![video_id.0, time::now()],
    )?;
    Ok(target)
}

/// Moves a rejected file to the trash.
pub fn trash_reject(
    conn: &Connection,
    storage: &StorageRoot,
    video_id: VideoId,
) -> Result<LogicalPath, MoveError> {
    let video = videos::get(conn, video_id)?;
    let path = rejected_path(&video)?;
    let target = trash_file(conn, storage, Some(video_id), TrashKind::Reject, &path)?;
    videos::set_path(conn, video_id, Some(&target))?;
    conn.execute(
        "UPDATE rejects SET status = 'TRASHED', resolved_at = ?2 WHERE video_id = ?1 \
         AND status = 'OPEN'",
        params![video_id.0, time::now()],
    )?;
    Ok(target)
}

fn rejected_path(video: &videos::Video) -> Result<LogicalPath, MoveError> {
    match &video.path {
        Some(p)
            if video.status == VideoStatus::Rejected && p.segments().next() == Some("rejected") =>
        {
            Ok(p.clone())
        }
        _ => Err(MoveError::Db(DbError::Conflict(format!(
            "video {} has no file in rejected/",
            video.id
        )))),
    }
}

/// A file in the trash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrashEntry {
    pub id: i64,
    pub video_id: Option<VideoId>,
    pub kind: String,
    pub original_path: String,
    pub trash_path: String,
    pub size_bytes: Option<i64>,
    pub created_at: String,
}

/// Files in the trash that were not purged, newest first.
pub fn trash_entries(conn: &Connection) -> Result<Vec<TrashEntry>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, video_id, kind, original_path, trash_path, size_bytes, created_at \
         FROM trash WHERE purged_at IS NULL AND restored_at IS NULL ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(TrashEntry {
            id: r.get(0)?,
            video_id: r.get::<_, Option<i64>>(1)?.map(VideoId),
            kind: r.get(2)?,
            original_path: r.get(3)?,
            trash_path: r.get(4)?,
            size_bytes: r.get(5)?,
            created_at: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// What a purge removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Purged {
    /// Trash entries whose files were deleted.
    pub files: usize,
    /// Videos removed from the catalog because their file is gone for good.
    pub videos: usize,
}

/// Deletes files from the trash for good: the only place where the pipeline deletes video
/// files, and only on an explicit request. `ids` = `None` purges the whole trash. Afterwards
/// the videos whose own file was purged are removed from the catalog
/// ([`forget_purged_videos`]).
pub fn purge_trash(
    conn: &Connection,
    storage: &StorageRoot,
    ids: Option<&[i64]>,
) -> Result<Purged, MoveError> {
    let mut purged = 0;
    for entry in trash_entries(conn)? {
        if ids.is_some_and(|ids| !ids.contains(&entry.id)) {
            continue;
        }
        let path = LogicalPath::new(entry.trash_path.clone()).map_err(FileError::from)?;
        if path.segments().next() != Some("trash") {
            continue;
        }
        let phys = storage.to_physical(&path);
        match std::fs::remove_file(&phys) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(MoveError::File(FileError::Io {
                    op: "delete",
                    path: entry.trash_path,
                    source: e,
                }));
            }
        }
        if let Some(dir) = phys.parent() {
            let _ = std::fs::remove_dir(dir);
        }
        conn.execute(
            "UPDATE trash SET purged_at = ?2 WHERE id = ?1",
            params![entry.id, time::now()],
        )?;
        purged += 1;
    }
    let videos = forget_purged_videos(conn)?.len();
    Ok(Purged {
        files: purged,
        videos,
    })
}

/// Removes videos whose file was purged from the trash from the catalog, together with
/// everything that refers to them (frames, jobs, events, duplicates, exceptions, rejects and
/// trash entries). A video qualifies when its current path is a purged trash entry and none of
/// its trash entries is still waiting in the trash. Idempotent: it also catches videos purged
/// before this existed. Returns the removed ids.
pub fn forget_purged_videos(conn: &Connection) -> Result<Vec<VideoId>, DbError> {
    let tx = conn.unchecked_transaction()?;
    let ids: Vec<VideoId> = {
        let mut stmt = tx.prepare_cached(
            "SELECT v.id FROM videos v \
             WHERE v.path LIKE 'trash/%' \
               AND EXISTS (SELECT 1 FROM trash t WHERE t.video_id = v.id \
                           AND t.trash_path = v.path AND t.purged_at IS NOT NULL) \
               AND NOT EXISTS (SELECT 1 FROM trash t WHERE t.video_id = v.id \
                               AND t.purged_at IS NULL AND t.restored_at IS NULL) \
             ORDER BY v.id",
        )?;
        stmt.query_map([], |r| r.get(0).map(VideoId))?
            .collect::<Result<_, _>>()?
    };
    for id in &ids {
        for sql in [
            "DELETE FROM duplicates WHERE video_id = ?1 OR existing_id = ?1",
            "DELETE FROM duplicate_exceptions WHERE video_a = ?1 OR video_b = ?1",
            "DELETE FROM rejects WHERE video_id = ?1",
            "DELETE FROM trash WHERE video_id = ?1",
            "DELETE FROM events WHERE video_id = ?1",
            "DELETE FROM jobs WHERE video_id = ?1",
            "DELETE FROM vpdq_frames WHERE video_id = ?1",
            "UPDATE videos SET replaced_by = NULL WHERE replaced_by = ?1",
            "DELETE FROM videos WHERE id = ?1",
        ] {
            tx.execute(sql, [id.0])?;
        }
    }
    tx.commit()?;
    if !ids.is_empty() {
        tracing::info!(count = ids.len(), "purged videos removed from the catalog");
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use crate::videos::{NewVideo, Origin};

    #[test]
    fn retry_moves_the_reject_back_to_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        storage.ensure_layout().unwrap();
        let file = LogicalPath::new("work/1/original.mp4").unwrap();
        std::fs::create_dir_all(storage.to_physical(&file).parent().unwrap()).unwrap();
        std::fs::write(storage.to_physical(&file), b"x").unwrap();
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "My Clip.mp4".into(),
                    inbox_relpath: None,
                    path: Some(file.clone()),
                },
            )?;
            reject_video(c, &storage, id, RejectReason::ProbeFailed, "x").unwrap();
            assert_eq!(open_rejects(c)?.len(), 1);
            let back = retry_reject(c, &storage, id).unwrap();
            assert_eq!(back.as_str(), "inbox/My Clip.mp4");
            assert!(storage.to_physical(&back).is_file());
            assert!(open_rejects(c)?.is_empty());
            assert!(retry_reject(c, &storage, id).is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn reject_moves_the_file_once_and_trash_records_it() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        storage.ensure_layout().unwrap();
        let file = LogicalPath::new("work/1/clip.avi").unwrap();
        std::fs::create_dir_all(storage.to_physical(&file).parent().unwrap()).unwrap();
        std::fs::write(storage.to_physical(&file), b"x").unwrap();
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "clip.avi".into(),
                    inbox_relpath: None,
                    path: Some(file.clone()),
                },
            )?;
            let event = reject_video(c, &storage, id, RejectReason::TooShort, "1 s").unwrap();
            assert!(matches!(event, Some(EventKind::VideoRejected { .. })));
            let v = videos::get(c, id)?;
            assert_eq!(v.status, VideoStatus::Rejected);
            let rejected = v.path.unwrap();
            assert_eq!(rejected.as_str(), format!("rejected/{id}/clip.avi"));
            assert!(storage.to_physical(&rejected).is_file());
            assert!(
                reject_video(c, &storage, id, RejectReason::TooShort, "1 s")
                    .unwrap()
                    .is_none()
            );

            let trashed = trash_file(c, &storage, Some(id), TrashKind::Reject, &rejected).unwrap();
            assert_eq!(trashed.as_str(), format!("trash/{id}/clip.avi"));
            assert!(storage.to_physical(&trashed).is_file());
            let n: i64 = c.query_row("SELECT COUNT(*) FROM trash", [], |r| r.get(0))?;
            assert_eq!(n, 1);
            assert_eq!(trash_entries(c)?.len(), 1);
            assert_eq!(purge_trash(c, &storage, None).unwrap().files, 1);
            assert!(!storage.to_physical(&trashed).exists());
            assert!(trash_entries(c)?.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn purging_a_video_file_removes_the_video_from_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        storage.ensure_layout().unwrap();
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let mut ids = Vec::new();
            for name in ["old.mp4", "new.mp4"] {
                let file = LogicalPath::new(format!("library/{name}")).unwrap();
                std::fs::write(storage.to_physical(&file), b"x").unwrap();
                ids.push(videos::insert(
                    c,
                    &NewVideo {
                        origin: Origin::Inbox,
                        original_name: name.into(),
                        inbox_relpath: None,
                        path: Some(file),
                    },
                )?);
            }
            let (old, new) = (ids[0], ids[1]);
            // The new video was remuxed: its original sits in the trash, the video stays.
            let remux_src = LogicalPath::new("library/new.avi").unwrap();
            std::fs::write(storage.to_physical(&remux_src), b"x").unwrap();
            trash_file(c, &storage, Some(new), TrashKind::RemuxOriginal, &remux_src).unwrap();
            // The old video was replaced and its file went to the trash.
            let old_path = videos::get(c, old)?.path.unwrap();
            let trashed = trash_file(c, &storage, Some(old), TrashKind::Replaced, &old_path).unwrap();
            videos::set_path(c, old, Some(&trashed))?;
            videos::set_status(c, old, VideoStatus::Replaced)?;
            c.execute("UPDATE videos SET replaced_by = ?2 WHERE id = ?1", [old.0, new.0])?;
            c.execute(
                "INSERT INTO duplicate_exceptions (video_a, video_b, created_at) VALUES (?1, ?2, 'x')",
                [old.0, new.0],
            )?;
            crate::events::append(
                c,
                &vp_core::events::Event::new(Some(old), EventKind::VideoTrashed { path: trashed }),
            )?;

            // Nothing is forgotten while the file can still be restored.
            assert!(forget_purged_videos(c)?.is_empty());
            let purged = purge_trash(c, &storage, None).unwrap();
            assert_eq!(purged, Purged { files: 2, videos: 1 });
            assert!(videos::find(c, old)?.is_none());
            assert!(videos::find(c, new)?.is_some());
            assert!(crate::events::for_video(c, old)?.is_empty());
            let left: i64 = c.query_row(
                "SELECT (SELECT COUNT(*) FROM trash WHERE video_id = ?1) \
                 + (SELECT COUNT(*) FROM duplicate_exceptions)",
                [old.0],
                |r| r.get(0),
            )?;
            assert_eq!(left, 0);
            // The remux original's entry of the kept video stays as a record.
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM trash WHERE video_id = ?1",
                [new.0],
                |r| r.get(0),
            )?;
            assert_eq!(n, 1);
            assert!(forget_purged_videos(c)?.is_empty());
            Ok(())
        })
        .unwrap();
    }
}
