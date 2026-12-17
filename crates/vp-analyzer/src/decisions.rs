//! Decisions on a duplicate, made in the UI.
//!
//! - [`Decision::Discard`]: the new video goes to the trash.
//! - [`Decision::KeepBoth`]: the pairs are recorded as "not a duplicate" and the new video is
//!   sorted like a unique one.
//! - [`Decision::Replace`]: the existing video goes to the trash and the new one is sorted.
//!
//! [`Analyzer::trash_video`] removes a library video by hand (from the video details page).

use serde::{Deserialize, Serialize};
use vp_catalog::DbError;
use vp_catalog::duplicates::{self, DuplicateStatus};
use vp_catalog::files::{self as cfiles, TrashKind};
use vp_catalog::jobs::{self, JobKind, NewJob};
use vp_catalog::videos::{self, VideoStatus};
use vp_core::VideoId;
use vp_core::events::EventKind;
use vp_core::paths::LogicalPath;

use crate::service::{AnalyzeError, Analyzer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Decision {
    Discard,
    KeepBoth,
    /// Replace this existing video with the new one.
    Replace {
        existing_id: VideoId,
    },
}

impl Decision {
    fn name(self) -> &'static str {
        match self {
            Decision::Discard => "discard",
            Decision::KeepBoth => "keep_both",
            Decision::Replace { .. } => "replace",
        }
    }
}

impl Analyzer {
    /// Applies a decision to a video with the status `DUPLICATE`.
    pub async fn resolve(&self, video_id: VideoId, decision: Decision) -> Result<(), AnalyzeError> {
        let storage = self.storage.clone();
        let (trashed, removed) = self
            .db
            .call(move |c| {
                let video = videos::get(c, video_id)?;
                if video.status != VideoStatus::Duplicate {
                    return Err(DbError::Conflict(format!(
                        "video {video_id} is not waiting for a duplicate decision"
                    )));
                }
                let open = duplicates::for_video(c, video_id)?
                    .into_iter()
                    .filter(|d| d.status == DuplicateStatus::Open)
                    .collect::<Vec<_>>();
                let tx = c.transaction()?;
                let trash = |path: &LogicalPath, id: VideoId, kind: TrashKind| {
                    cfiles::trash_file(&tx, &storage, Some(id), kind, path)
                        .map_err(|e| DbError::Conflict(e.to_string()))
                };
                let mut trashed: Vec<(VideoId, LogicalPath)> = Vec::new();
                let mut removed: Vec<VideoId> = Vec::new();
                match decision {
                    Decision::Discard => {
                        if let Some(p) = &video.path {
                            trashed.push((video_id, trash(p, video_id, TrashKind::Duplicate)?));
                        }
                        videos::set_path(&tx, video_id, trashed.last().map(|(_, p)| p))?;
                        videos::set_status(&tx, video_id, VideoStatus::Discarded)?;
                        duplicates::resolve_for_video(&tx, video_id, DuplicateStatus::Discarded)?;
                        removed.push(video_id);
                    }
                    Decision::KeepBoth => {
                        for d in &open {
                            duplicates::add_exception(&tx, video_id, d.existing_id)?;
                        }
                        duplicates::resolve_for_video(
                            &tx,
                            video_id,
                            DuplicateStatus::NotDuplicate,
                        )?;
                        videos::set_status(&tx, video_id, VideoStatus::Hashed)?;
                        jobs::enqueue(&tx, &NewJob::new(JobKind::Sort, Some(video_id)))?;
                    }
                    Decision::Replace { existing_id } => {
                        if !open.iter().any(|d| d.existing_id == existing_id) {
                            return Err(DbError::Conflict(format!(
                                "video {existing_id} is not an open match of {video_id}"
                            )));
                        }
                        let existing = videos::get(&tx, existing_id)?;
                        let mut new_path = existing.path.clone();
                        if let Some(p) = &existing.path
                            && storage.to_physical(p).exists()
                        {
                            let t = trash(p, existing_id, TrashKind::Replaced)?;
                            trashed.push((existing_id, t.clone()));
                            new_path = Some(t);
                        }
                        videos::set_path(&tx, existing_id, new_path.as_ref())?;
                        videos::set_status(&tx, existing_id, VideoStatus::Replaced)?;
                        tx.execute(
                            "UPDATE videos SET replaced_by = ?2 WHERE id = ?1",
                            rusqlite::params![existing_id.0, video_id.0],
                        )?;
                        removed.push(existing_id);
                        // The other matches stay valid duplicates of a video that is kept.
                        for d in &open {
                            let status = if d.existing_id == existing_id {
                                DuplicateStatus::Replaced
                            } else {
                                duplicates::add_exception(&tx, video_id, d.existing_id)?;
                                DuplicateStatus::NotDuplicate
                            };
                            duplicates::resolve(&tx, d.id, status)?;
                        }
                        videos::set_status(&tx, video_id, VideoStatus::Hashed)?;
                        jobs::enqueue(&tx, &NewJob::new(JobKind::Sort, Some(video_id)))?;
                    }
                }
                tx.commit()?;
                Ok((trashed, removed))
            })
            .await?;

        for id in removed {
            if let Err(e) = self.matcher.remove_video(id) {
                tracing::warn!(video = %id, error = %e, "removing the video from the index failed");
            }
        }
        if let Decision::KeepBoth | Decision::Replace { .. } = decision {
            let open: Vec<VideoId> = self
                .db
                .call(move |c| duplicates::for_video(c, video_id))
                .await?
                .into_iter()
                .filter(|d| d.status == DuplicateStatus::NotDuplicate)
                .map(|d| d.existing_id)
                .collect();
            for other in open {
                self.matcher.add_exception(video_id, other).await.ok();
            }
        }
        for (id, path) in trashed {
            self.bus.publish(Some(id), EventKind::VideoTrashed { path });
        }
        self.bus.publish(
            Some(video_id),
            EventKind::DuplicateResolved {
                action: decision.name().to_owned(),
            },
        );
        Ok(())
    }
}

impl Analyzer {
    /// Moves a library video (`STORED` or `UNORGANIZED`) to the trash: the file goes to
    /// `trash/<id>/`, the video gets the status `DISCARDED`, its jobs are cancelled and it
    /// leaves the duplicate index. Returns the trash path, or `None` if the video was already
    /// discarded (idempotent).
    ///
    /// Refused while a new video waits for a duplicate decision against this one, because
    /// "replace" would then trash it a second time.
    pub async fn trash_video(
        &self,
        video_id: VideoId,
    ) -> Result<Option<LogicalPath>, AnalyzeError> {
        let storage = self.storage.clone();
        let trashed = self
            .db
            .call(move |c| {
                let video = videos::get(c, video_id)?;
                if video.status == VideoStatus::Discarded {
                    return Ok(None);
                }
                if !video.status.in_library() {
                    return Err(DbError::Conflict(format!(
                        "video {video_id} is not in the library ({})",
                        video.status
                    )));
                }
                if let Some(d) = duplicates::list_open(c)?
                    .into_iter()
                    .find(|d| d.existing_id == video_id)
                {
                    return Err(DbError::Conflict(format!(
                        "video {} waits for a duplicate decision against this video; decide it first",
                        d.video_id
                    )));
                }
                let tx = c.transaction()?;
                let mut path = video.path.clone();
                if let Some(p) = &video.path
                    && storage.to_physical(p).exists()
                {
                    path = Some(
                        cfiles::trash_file(&tx, &storage, Some(video_id), TrashKind::Manual, p)
                            .map_err(|e| DbError::Conflict(e.to_string()))?,
                    );
                }
                videos::set_path(&tx, video_id, path.as_ref())?;
                videos::set_status(&tx, video_id, VideoStatus::Discarded)?;
                jobs::cancel_for_video(&tx, video_id)?;
                tx.commit()?;
                Ok(Some(path))
            })
            .await?;
        let Some(path) = trashed else {
            return Ok(None);
        };
        if let Err(e) = self.matcher.remove_video(video_id) {
            tracing::warn!(video = %video_id, error = %e, "removing the video from the index failed");
        }
        if let Some(p) = &path {
            self.bus
                .publish(Some(video_id), EventKind::VideoTrashed { path: p.clone() });
        }
        Ok(path)
    }
}
