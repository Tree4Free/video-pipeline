//! Decisions on a duplicate, made in the UI.
//!
//! - [`Decision::Discard`]: the new video goes to the trash.
//! - [`Decision::KeepBoth`]: the pairs are recorded as "not a duplicate" and the new video is
//!   sorted like a unique one.
//! - [`Decision::Replace`]: the existing video goes to the trash and the new one is filed
//!   under its file name.
//!
//! [`Analyzer::keep_library_for_identical`] discards every new video that is the identical file
//! of a library video. [`Analyzer::trash_video`] removes a library video by hand (from the video details page).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use vp_catalog::DbError;
use vp_catalog::duplicates::{self, DuplicateStatus, ReplacedNames};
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
                        let names = ReplacedNames::of(&tx, &existing)?;
                        // Without a file the path is released: the new video needs it.
                        let mut new_path = None;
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
                        // The new video takes over the file name of the one it replaces.
                        let sort = NewJob::new(JobKind::Sort, Some(video_id))
                            .payload(serde_json::json!({ "replaces": names }));
                        jobs::enqueue(&tx, &sort)?;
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

/// Result of [`Analyzer::keep_library_for_identical`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkDiscard {
    /// New videos moved to the trash.
    pub discarded: usize,
    /// New videos left waiting: the library file is not on disk, the new file could not be
    /// moved, or the video was decided in the meantime.
    pub skipped: usize,
}

impl Analyzer {
    /// Applies [`Decision::Discard`] to every waiting video that is the identical file of a
    /// library video. Matches that only show the same content are not touched. A video is
    /// skipped unless the file of an identical library video is really on disk, so the last
    /// copy never goes to the trash.
    pub async fn keep_library_for_identical(&self) -> Result<BulkDiscard, AnalyzeError> {
        let pairs = self
            .db
            .call(|c| duplicates::identical_to_library(c))
            .await?;
        let mut by_video: BTreeMap<VideoId, Vec<VideoId>> = BTreeMap::new();
        for (new, existing) in pairs {
            by_video.entry(new).or_default().push(existing);
        }
        let mut result = BulkDiscard::default();
        for (new, existing) in by_video {
            let paths = self
                .db
                .call(move |c| {
                    existing
                        .into_iter()
                        .map(|id| Ok(videos::get(c, id)?.path))
                        .collect::<Result<Vec<_>, DbError>>()
                })
                .await?;
            let storage = self.storage.clone();
            let on_disk = tokio::task::spawn_blocking(move || {
                paths
                    .iter()
                    .flatten()
                    .any(|p| storage.resolve_existing(p).is_ok())
            })
            .await
            .unwrap_or(false);
            if !on_disk {
                tracing::warn!(video = %new, "identical library file is not on disk; duplicate kept waiting");
                result.skipped += 1;
                continue;
            }
            match self.resolve(new, Decision::Discard).await {
                Ok(()) => result.discarded += 1,
                Err(AnalyzeError::Db(DbError::Conflict(reason))) => {
                    tracing::warn!(video = %new, reason, "identical duplicate skipped");
                    result.skipped += 1;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(result)
    }

    /// Moves a video to the trash by hand, whatever its state. Returns the trash path, or
    /// `None` if the video's file is already in the trash (idempotent).
    ///
    /// - `DUPLICATE`: the same as the decision [`Decision::Discard`].
    /// - `REJECTED`: the file goes from `rejected/` to the trash and the reject is closed.
    /// - Every other state (library videos and videos still in the pipeline): the file goes to
    ///   `trash/<id>/`, the video gets the status `DISCARDED`, its queued jobs are cancelled
    ///   and it leaves the duplicate index.
    ///
    /// Refused while a job works on the video (try again when it is done) and while a new
    /// video waits for a duplicate decision against this one ("replace" would trash it a
    /// second time).
    pub async fn trash_video(
        &self,
        video_id: VideoId,
    ) -> Result<Option<LogicalPath>, AnalyzeError> {
        let video = self.db.call(move |c| videos::get(c, video_id)).await?;
        if !can_trash(&video) {
            return Ok(None);
        }
        if video.status == VideoStatus::Duplicate {
            self.resolve(video_id, Decision::Discard).await?;
            let video = self.db.call(move |c| videos::get(c, video_id)).await?;
            return Ok(video.path);
        }
        let storage = self.storage.clone();
        let path = self
            .db
            .call(move |c| {
                let video = videos::get(c, video_id)?;
                if video.status == VideoStatus::Rejected {
                    return cfiles::trash_reject(c, &storage, video_id)
                        .map(Some)
                        .map_err(|e| DbError::Conflict(e.to_string()));
                }
                if jobs::running(c, None)?
                    .iter()
                    .any(|j| j.video_id == Some(video_id))
                {
                    return Err(DbError::Conflict(format!(
                        "a job is working on video {video_id}; try again when it is done"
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
                Ok(path)
            })
            .await?;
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

/// Whether [`Analyzer::trash_video`] has something to do: the video is not discarded or
/// replaced, and its file is not in the trash already.
pub fn can_trash(video: &videos::Video) -> bool {
    !matches!(video.status, VideoStatus::Discarded | VideoStatus::Replaced)
        && !video
            .path
            .as_ref()
            .is_some_and(|p| p.segments().next() == Some("trash"))
}
