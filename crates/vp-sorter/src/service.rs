//! The sort job: files a unique video into the library.
//!
//! Steps for a video in `work/<id>/`:
//!
//! 1. Artist and title from the original file name ([`naming::analyze`]). Only artists in the
//!    artist list are assigned: a video of an unknown artist is filed as unorganized with a
//!    suggestion for the user (or, with `auto_add_artists_from_separator`, the artist is added).
//! 2. Remux decision ([`remux::decide`]): an MP4 is filed as is; other containers are remuxed
//!    losslessly into `staging/<id>/` when nothing would be lost, otherwise the original is
//!    filed in its own container.
//! 3. A free target name (` (2)`, ` (3)`, ...) and an atomic move into the library. After a
//!    remux the original goes to the trash.
//!
//! A video that replaces a duplicate (`replaces` in the job payload) keeps the folder, file name,
//! artist and title of the original instead; only the extension follows the new file.
//!
//! The job is idempotent: the chosen target is stored in the job payload before the move, so a
//! retry after a crash finds the file at the target and only finishes the catalog update.
//!
//! The sorter also runs the `rename` jobs, which give files that are already in the library the
//! name that the current naming rules produce (queued by a database migration).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use vp_catalog::duplicates::{LibraryNames, ReplacedNames};
use vp_catalog::files::{self as cfiles, MoveError, TrashKind};
use vp_catalog::jobs::{self, Job, JobKind};
use vp_catalog::videos::{self, Origin, Suggestion, Video, VideoStatus};
use vp_catalog::{Db, DbError, artists};
use vp_core::events::{EventBus, EventKind, RejectReason};
use vp_core::files::{self, FileError};
use vp_core::paths::{LogicalPath, PathError, StorageRoot};

use crate::naming::{self, Artist, ArtistIndex, NameInput, Outcome};
use crate::remux::{self, FfmpegTools, RemuxDecision, RemuxTools, ToolError};
use crate::settings;

/// Lease owner of sort jobs.
pub const OWNER: &str = "sorter";
const LEASE: Duration = Duration::from_secs(300);
const RETRY_BACKOFF: chrono::Duration = chrono::Duration::seconds(60);
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum SortError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Move(#[from] MoveError),
    #[error(transparent)]
    File(#[from] FileError),
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("remux tools unavailable: {0}")]
    ToolsUnavailable(String),
    #[error("{0}")]
    Invalid(String),
}

impl From<rusqlite::Error> for SortError {
    fn from(e: rusqlite::Error) -> Self {
        SortError::Db(e.into())
    }
}

/// Progress stored in the job payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Progress {
    /// The library path chosen for the video, stored before the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<LogicalPath>,
    /// The file that is moved to the target (the original or the remuxed copy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<LogicalPath>,
    /// The original, when a remuxed copy is filed instead (goes to the trash afterwards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original: Option<LogicalPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suggestion: Option<Suggestion>,
    /// The video that this one replaces, set by the duplicate decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replaces: Option<ReplacedNames>,
}

/// What the sort job did.
#[derive(Debug, Clone, PartialEq)]
pub enum SortOutcome {
    Skipped(&'static str),
    Stored(LogicalPath),
    Unorganized(LogicalPath),
    Rejected,
}

/// What a rename job did.
#[derive(Debug, Clone, PartialEq)]
pub enum RenameOutcome {
    Skipped(&'static str),
    Renamed(LogicalPath),
}

/// Payload of a rename job.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RenameProgress {
    /// The new path, stored before the file is renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<LogicalPath>,
}

/// Result of [`Sorter::accept_suggestion`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcceptedSuggestion {
    /// Number of videos filed under the artist.
    pub filed: usize,
    /// Videos that could not be filed, with the error.
    pub failed: Vec<(vp_core::VideoId, String)>,
}

/// Runs sort jobs.
pub struct Sorter<T: RemuxTools = FfmpegTools> {
    db: Db,
    bus: EventBus,
    storage: StorageRoot,
    tools: T,
    wake: Notify,
}

impl<T: RemuxTools> std::fmt::Debug for Sorter<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sorter").finish_non_exhaustive()
    }
}

impl<T: RemuxTools + 'static> Sorter<T> {
    pub fn new(db: Db, bus: EventBus, storage: StorageRoot, tools: T) -> Arc<Self> {
        Arc::new(Self {
            db,
            bus,
            storage,
            tools,
            wake: Notify::new(),
        })
    }

    /// Wakes the job loop.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Runs sort and rename jobs one at a time until `shutdown`.
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let waker = self.clone();
        let mut events = self.bus.subscribe();
        let listener = tokio::spawn(async move {
            while let Ok(e) = events.recv().await {
                if matches!(e.kind, EventKind::VideoUnique) {
                    waker.wake();
                }
            }
        });
        while !shutdown.is_cancelled() {
            match self.run_next().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => warn!(error = %e, "sort queue error"),
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(POLL) => {}
            }
        }
        listener.abort();
    }

    /// Claims and runs the next sort job, or the next rename job when nothing waits for
    /// sorting. `false` if none was ready.
    pub async fn run_next(self: &Arc<Self>) -> Result<bool, SortError> {
        let lease = chrono::Duration::from_std(LEASE).expect("lease fits");
        let Some(job) = self
            .db
            .call(move |c| {
                let now = Utc::now();
                match jobs::claim(c, JobKind::Sort, OWNER, lease, now)? {
                    Some(job) => Ok(Some(job)),
                    None => jobs::claim(c, JobKind::Rename, OWNER, lease, now),
                }
            })
            .await?
        else {
            return Ok(false);
        };
        let id = job.id;
        // Remuxing a large file takes longer than the lease: keep extending it.
        let db = self.db.clone();
        let keepalive = tokio::spawn(async move {
            loop {
                tokio::time::sleep(LEASE / 3).await;
                let r = db
                    .call(move |c| jobs::extend_lease(c, id, OWNER, lease, Utc::now()))
                    .await;
                if r.is_err() {
                    break;
                }
            }
        });
        let result = match job.kind {
            JobKind::Rename => self.rename(&job).await.map(drop),
            _ => self.handle(&job).await.map(drop),
        };
        keepalive.abort();
        if let Err(e) = result {
            let msg = e.to_string();
            warn!(job = %id, video = ?job.video_id, kind = %job.kind, error = %msg, "sorter job failed");
            self.db
                .call(move |c| jobs::fail(c, id, OWNER, &msg, true, RETRY_BACKOFF, Utc::now()))
                .await?;
        }
        Ok(true)
    }

    /// Runs one claimed sort job and completes it.
    pub async fn handle(&self, job: &Job) -> Result<SortOutcome, SortError> {
        let job_id = job.id;
        let complete =
            |db: Db| async move { db.call(move |c| jobs::complete(c, job_id, OWNER)).await };
        let Some(video_id) = job.video_id else {
            complete(self.db.clone()).await?;
            return Ok(SortOutcome::Skipped("no video"));
        };
        let video = self.db.call(move |c| videos::find(c, video_id)).await?;
        let Some(video) = video.filter(|v| v.status == VideoStatus::Hashed) else {
            complete(self.db.clone()).await?;
            return Ok(SortOutcome::Skipped("not waiting for sorting"));
        };
        let mut progress: Progress =
            serde_json::from_value(job.payload.clone()).unwrap_or_default();

        if progress.target.is_none() && video.origin == Origin::Import {
            progress = match progress.replaces.and_then(|r| r.library) {
                Some(names) => self.plan_import_replacement(job, &video, names).await?,
                None => self.plan_in_place(&video).await?,
            };
        } else if progress.target.is_none() {
            match self.plan(job, &video, progress.replaces).await? {
                Some(p) => progress = p,
                None => {
                    complete(self.db.clone()).await?;
                    return Ok(SortOutcome::Rejected);
                }
            }
        }
        let target = progress.target.clone().expect("planned");
        let source = progress.source.clone().expect("planned");

        // Move unless a previous attempt already did.
        let src_phys = self.storage.to_physical(&source);
        let dst_phys = self.storage.to_physical(&target);
        if source == target {
            if !dst_phys.exists() {
                return Err(SortError::Invalid(format!("{target} does not exist")));
            }
        } else if src_phys.exists() {
            files::move_file(&self.storage, &source, &target)?;
        } else if !dst_phys.exists() {
            return Err(SortError::Invalid(format!(
                "neither {source} nor {target} exists"
            )));
        }

        let unorganized = progress.rule.as_deref() == Some("unorganized");
        let artist_name = progress.artist.clone();
        let title = progress.title.clone().unwrap_or_default();
        let rule = progress.rule.clone().unwrap_or_default();
        let original = progress.original.clone();
        let suggestion = progress.suggestion.clone();
        let storage = self.storage.clone();
        let t = target.clone();
        let (added, trashed) = self
            .db
            .call(move |c| {
                let tx = c.transaction()?;
                let mut added = None;
                let artist_id = match &artist_name {
                    Some(name) => {
                        let (id, created) = artists::find_or_create(&tx, name)?;
                        if created {
                            added = Some((id, name.clone()));
                        }
                        Some(id)
                    }
                    None => None,
                };
                let status = if unorganized {
                    VideoStatus::Unorganized
                } else {
                    VideoStatus::Stored
                };
                videos::set_sorted(&tx, video_id, status, &t, artist_id, &title, &rule)?;
                if suggestion.is_some() {
                    videos::set_suggestion(&tx, video_id, suggestion.as_ref())?;
                }
                let mut trashed = None;
                if let Some(orig) = &original
                    && storage.to_physical(orig).exists()
                {
                    trashed = Some(
                        cfiles::trash_file(
                            &tx,
                            &storage,
                            Some(video_id),
                            TrashKind::RemuxOriginal,
                            orig,
                        )
                        .map_err(|e| match e {
                            MoveError::Db(e) => e,
                            MoveError::File(e) => DbError::Conflict(e.to_string()),
                        })?,
                    );
                }
                jobs::complete(&tx, job_id, OWNER)?;
                tx.commit()?;
                Ok((added, trashed))
            })
            .await?;
        self.cleanup_dirs(video_id);

        if let Some((artist_id, name)) = added {
            self.bus
                .publish(None, EventKind::ArtistAdded { artist_id, name });
        }
        if let Some(path) = trashed {
            self.bus
                .publish(Some(video_id), EventKind::VideoTrashed { path });
        }
        if unorganized {
            self.bus.publish(
                Some(video_id),
                EventKind::VideoUnorganized {
                    path: target.clone(),
                    suggested_artist: progress.suggestion.map(|s| s.artist),
                },
            );
            info!(video = %video_id, path = %target, "video filed as unorganized");
            Ok(SortOutcome::Unorganized(target))
        } else {
            self.bus.publish(
                Some(video_id),
                EventKind::VideoStored {
                    path: target.clone(),
                    artist: progress.artist.clone(),
                    title: progress.title.clone().unwrap_or_default(),
                    rule: progress.rule.clone().unwrap_or_default(),
                },
            );
            info!(video = %video_id, path = %target, "video stored");
            Ok(SortOutcome::Stored(target))
        }
    }

    /// Runs one claimed rename job and completes it: renames the file of a stored video inside
    /// its folder to the name that its artist and title give. Everything happens in one
    /// database call, so no other catalog operation sees the file between its two names.
    pub async fn rename(&self, job: &Job) -> Result<RenameOutcome, SortError> {
        let (job, storage) = (job.clone(), self.storage.clone());
        self.db
            .call(move |c| Ok(rename_stored(c, &storage, &job)))
            .await?
    }

    /// An imported video stays where it is, under the artist, title and rule that the import
    /// read from its folder.
    async fn plan_in_place(&self, video: &Video) -> Result<Progress, SortError> {
        let path = video.path.clone().ok_or_else(|| {
            SortError::Invalid(format!("imported video {} has no file", video.id))
        })?;
        let artist = match video.artist_id {
            Some(id) => Some(self.db.call(move |c| artists::get(c, id)).await?.name),
            None => None,
        };
        let title = video.title.clone().unwrap_or_else(|| {
            let name = path.file_name();
            name.rsplit_once('.')
                .map_or(name, |(stem, _)| stem)
                .to_owned()
        });
        Ok(Progress {
            target: Some(path.clone()),
            source: Some(path),
            original: None,
            artist,
            title: Some(title),
            rule: Some(video.sort_rule.clone().unwrap_or_else(|| "import".into())),
            suggestion: None,
            replaces: None,
        })
    }

    /// An imported video that replaces a library video moves to the place of the original. Like
    /// every import it is not remuxed.
    async fn plan_import_replacement(
        &self,
        job: &Job,
        video: &Video,
        names: LibraryNames,
    ) -> Result<Progress, SortError> {
        let source = video.path.clone().ok_or_else(|| {
            SortError::Invalid(format!("imported video {} has no file", video.id))
        })?;
        let target = replacement_path(&names.path, &extension(source.file_name()))?;
        let target = files::free_target(&self.storage, &target)?;
        let progress = replacement_progress(names, target, source, None);
        self.store_progress(job, &progress).await?;
        Ok(progress)
    }

    async fn store_progress(&self, job: &Job, progress: &Progress) -> Result<(), SortError> {
        let payload = serde_json::to_value(progress).map_err(DbError::from)?;
        let job_id = job.id;
        self.db
            .call(move |c| jobs::set_payload(c, job_id, OWNER, &payload))
            .await?;
        Ok(())
    }

    /// Files a library video manually under `artist` (or, with `None`, under the folder for
    /// videos without an artist) and `title`. Used by the UI for unsorted videos and to change
    /// the artist or title of a stored video. The file keeps its extension.
    pub async fn assign(
        &self,
        video_id: vp_core::VideoId,
        artist: Option<String>,
        title: String,
    ) -> Result<LogicalPath, SortError> {
        let title = vp_core::paths::nfc(title.trim());
        if title.is_empty() {
            return Err(SortError::Invalid("the title is empty".into()));
        }
        let artist = artist
            .map(|a| vp_core::paths::nfc(a.trim()))
            .filter(|a| !a.is_empty());
        // An alias or another spelling files into the folder of the known artist.
        let artist = match artist {
            Some(name) => Some(
                self.db
                    .call(move |c| match artists::resolve(c, &name)? {
                        Some(id) => Ok(artists::get(c, id)?.name),
                        None => Ok(name),
                    })
                    .await?,
            ),
            None => None,
        };
        let rule = if artist.is_some() {
            "manual"
        } else {
            "no_artist"
        };
        self.refile(video_id, artist, Some(title), rule).await
    }

    /// Accepts the suggested artist `suggested`: files its videos under `artist`, each with
    /// its suggested title. The artist is added unless it exists. Every video is filed on its
    /// own, so after a failure the rest keeps the suggestion and can be accepted again.
    pub async fn accept_suggestion(
        &self,
        suggested: &str,
        artist: &str,
    ) -> Result<AcceptedSuggestion, SortError> {
        if artist.trim().is_empty() {
            return Err(SortError::Invalid("the artist name is empty".into()));
        }
        let name = suggested.to_owned();
        let videos = self
            .db
            .call(move |c| artists::suggestion(c, &name))
            .await?
            .map(|s| s.videos)
            .unwrap_or_default();
        let mut result = AcceptedSuggestion::default();
        for video in videos {
            let Some(suggestion) = video.suggestion else {
                continue;
            };
            match self
                .assign(video.id, Some(artist.to_owned()), suggestion.title)
                .await
            {
                Ok(_) => result.filed += 1,
                Err(e) => {
                    warn!(video = %video.id, error = %e, "filing a suggested artist failed");
                    result.failed.push((video.id, e.to_string()));
                }
            }
        }
        Ok(result)
    }

    /// Moves a library video to the path that its current artist and title give (after an
    /// artist was renamed or merged).
    pub async fn refile_current(
        &self,
        video_id: vp_core::VideoId,
    ) -> Result<LogicalPath, SortError> {
        let video = self.db.call(move |c| videos::get(c, video_id)).await?;
        let artist = match video.artist_id {
            Some(id) => Some(self.db.call(move |c| artists::get(c, id)).await?.name),
            None => None,
        };
        let rule = video.sort_rule.clone().unwrap_or_else(|| "manual".into());
        self.refile(video_id, artist, video.title.clone(), &rule)
            .await
    }

    async fn refile(
        &self,
        video_id: vp_core::VideoId,
        artist: Option<String>,
        title: Option<String>,
        rule: &str,
    ) -> Result<LogicalPath, SortError> {
        let video = self.db.call(move |c| videos::get(c, video_id)).await?;
        if !video.status.in_library() {
            return Err(SortError::Invalid(format!(
                "video {video_id} is not in the library"
            )));
        }
        let current = video
            .path
            .clone()
            .ok_or_else(|| SortError::Invalid(format!("video {video_id} has no file")))?;
        let title = title
            .or(video.title.clone())
            .unwrap_or_else(|| naming::strip_extension(&video.original_name).to_owned());
        let cfg = self.db.call(|c| settings::load(c)).await?;
        let ext = extension(current.file_name());
        let wanted = match &artist {
            Some(a) => Outcome::Sorted {
                group: naming::letter_group(a, &cfg),
                artist: a.clone(),
                title: title.clone(),
                rule: naming::Rule::Manual,
                new_artist: false,
            }
            .target_path_with_ext(&cfg, &ext),
            None => naming::no_artist_path(&cfg, &title, &ext),
        };
        let wanted = LogicalPath::new(wanted)?;
        let target = if wanted == current {
            wanted
        } else {
            let t = files::free_target(&self.storage, &wanted)?;
            files::move_file(&self.storage, &current, &t)?;
            t
        };
        let t = target.clone();
        let a = artist.clone();
        let ti = title.clone();
        let r = rule.to_owned();
        let added = self
            .db
            .call(move |c| {
                let tx = c.transaction()?;
                let mut added = None;
                let artist_id = match &a {
                    Some(name) => {
                        let (id, created) = artists::find_or_create(&tx, name)?;
                        if created {
                            added = Some((id, name.clone()));
                        }
                        Some(id)
                    }
                    None => None,
                };
                videos::set_sorted(&tx, video_id, VideoStatus::Stored, &t, artist_id, &ti, &r)?;
                tx.commit()?;
                Ok(added)
            })
            .await?;
        if let Some((artist_id, name)) = added {
            self.bus
                .publish(None, EventKind::ArtistAdded { artist_id, name });
        }
        self.bus.publish(
            Some(video_id),
            EventKind::VideoStored {
                path: target.clone(),
                artist,
                title,
                rule: rule.to_owned(),
            },
        );
        Ok(target)
    }

    /// Decides name, container and target and stores them in the job payload. `None` if the
    /// video was rejected instead.
    async fn plan(
        &self,
        job: &Job,
        video: &Video,
        replaces: Option<ReplacedNames>,
    ) -> Result<Option<Progress>, SortError> {
        let video_id = video.id;
        let source = video
            .path
            .clone()
            .ok_or_else(|| SortError::Invalid(format!("video {video_id} has no file")))?;
        let probe = video
            .probe
            .clone()
            .ok_or_else(|| SortError::Invalid(format!("video {video_id} was not probed")))?;
        let (cfg, artist_list) = self
            .db
            .call(|c| Ok((settings::load(c)?, artists::list(c)?)))
            .await?;
        let index = ArtistIndex::new(
            &artist_list
                .into_iter()
                .map(|a| Artist::new(a.name).with_aliases(a.aliases))
                .collect::<Vec<_>>(),
            cfg.matching,
        );
        // An original that was not filed yet still gives its name.
        let (original_name, inbox_relpath, library) = match replaces {
            Some(r) => (r.original_name, r.inbox_relpath, r.library),
            None => (
                video.original_name.clone(),
                video.inbox_relpath.clone(),
                None,
            ),
        };
        let parent = inbox_relpath
            .as_deref()
            .and_then(|p| p.rsplit_once('/'))
            .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(dir).to_owned());
        let mut input = NameInput::new(&original_name);
        if let Some(p) = parent.as_deref() {
            input = input.with_parent(p);
        }
        let mut outcome = naming::analyze(input, &cfg, &index);
        let mut suggestion = None;
        if let Outcome::Sorted {
            artist,
            title,
            new_artist: true,
            ..
        } = &outcome
            && !cfg.auto_add_artists_from_separator
        {
            suggestion = Some(Suggestion {
                artist: artist.clone(),
                title: title.clone(),
            });
            outcome = naming::unorganized(&original_name);
        }

        // A video with a suggestion waits for the user, so it is never rejected.
        if matches!(outcome, Outcome::Unorganized { .. })
            && suggestion.is_none()
            && library.is_none()
            && !cfg.unorganized_fallback
        {
            let storage = self.storage.clone();
            let event = self
                .db
                .call(move |c| {
                    cfiles::reject_video(
                        c,
                        &storage,
                        video_id,
                        RejectReason::SortNoRule,
                        "no artist found in the file name",
                    )
                    .map_err(|e| match e {
                        MoveError::Db(e) => e,
                        MoveError::File(e) => DbError::Conflict(e.to_string()),
                    })
                })
                .await?;
            if let Some(event) = event {
                self.bus.publish(Some(video_id), event);
            }
            return Ok(None);
        }

        let ext = extension(source.file_name());
        let (file_to_place, extension, original) =
            match remux::decide(&probe, &ext, cfg.remux_to_mp4) {
                RemuxDecision::NotNeeded => {
                    (source.clone(), naming::LIBRARY_EXTENSION.to_owned(), None)
                }
                RemuxDecision::Disabled => (source.clone(), ext.clone(), None),
                RemuxDecision::Keep { reason } => {
                    info!(video = %video_id, reason, "keeping the original container");
                    (source.clone(), ext.clone(), None)
                }
                RemuxDecision::Remux(spec) => {
                    match self.remux(video_id, &source, &spec, &probe).await? {
                        Some(staged) => (
                            staged,
                            naming::LIBRARY_EXTENSION.to_owned(),
                            Some(source.clone()),
                        ),
                        None => (source.clone(), ext.clone(), None),
                    }
                }
            };

        if let Some(names) = library {
            let target = replacement_path(&names.path, &extension)?;
            let target = files::free_target(&self.storage, &target)?;
            let progress = replacement_progress(names, target, file_to_place, original);
            self.store_progress(job, &progress).await?;
            return Ok(Some(progress));
        }

        let target = LogicalPath::new(outcome.target_path_with_ext(&cfg, &extension))?;
        let target = files::free_target(&self.storage, &target)?;
        let (artist, title, rule) = match &outcome {
            Outcome::Sorted {
                artist,
                title,
                rule,
                ..
            } => (
                Some(artist.clone()),
                title.clone(),
                rule.as_str().to_owned(),
            ),
            Outcome::Unorganized { name } => (None, name.clone(), "unorganized".to_owned()),
        };
        let progress = Progress {
            target: Some(target),
            source: Some(file_to_place),
            original,
            artist,
            title: Some(title),
            rule: Some(rule),
            suggestion,
            replaces: None,
        };
        self.store_progress(job, &progress).await?;
        Ok(Some(progress))
    }

    /// Remuxes into `staging/<id>/`. `None` if the remux failed and the original is filed
    /// instead.
    async fn remux(
        &self,
        video_id: vp_core::VideoId,
        source: &LogicalPath,
        spec: &remux::RemuxSpec,
        probe: &vp_core::probe::ProbeInfo,
    ) -> Result<Option<LogicalPath>, SortError> {
        let dir = LogicalPath::from_segments(["staging", video_id.0.to_string().as_str()])?;
        let stem = source
            .file_name()
            .rsplit_once('.')
            .map_or(source.file_name(), |(s, _)| s);
        let staged = dir.join(&format!("{stem}.mp4"))?;
        let part = dir.join("remux.mp4.part")?;
        let staged_phys = self.storage.to_physical(&staged);
        if staged_phys.exists() {
            // A previous attempt finished the remux.
            return Ok(Some(staged));
        }
        let part_phys = self.storage.to_physical(&part);
        std::fs::create_dir_all(self.storage.to_physical(&dir)).map_err(|e| FileError::Io {
            op: "create folder",
            path: dir.to_string(),
            source: e,
        })?;
        let src_phys = self.storage.to_physical(source);
        match remux::remux_and_check(&self.tools, &src_phys, &part_phys, spec, probe).await {
            Ok(_) => {
                files::move_file(&self.storage, &part, &staged)?;
                Ok(Some(staged))
            }
            Err(ToolError::Unavailable(m)) => Err(SortError::ToolsUnavailable(m)),
            Err(ToolError::Failed(m)) => {
                warn!(video = %video_id, error = %m, "remux failed; filing the original container");
                Ok(None)
            }
        }
    }

    /// Removes the empty `work/<id>/`, `staging/<id>/` and `duplicates/<id>/` folders (folders
    /// only, never files).
    fn cleanup_dirs(&self, video_id: vp_core::VideoId) {
        for area in ["work", "staging", "duplicates"] {
            let dir = self.storage.root().join(area).join(video_id.0.to_string());
            let _ = remove_empty_dir(&dir);
        }
    }
}

/// The path of a replaced library video with the extension of the new file.
fn replacement_path(original: &LogicalPath, ext: &str) -> Result<LogicalPath, PathError> {
    let stem = naming::strip_extension(original.file_name());
    let name = if ext.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    };
    match original.parent() {
        Some(dir) => dir.join(&name),
        None => LogicalPath::new(name),
    }
}

/// Files `source` at `target` with the artist and title of the replaced video.
fn replacement_progress(
    names: LibraryNames,
    target: LogicalPath,
    source: LogicalPath,
    original: Option<LogicalPath>,
) -> Progress {
    let title = names
        .title
        .unwrap_or_else(|| naming::strip_extension(names.path.file_name()).to_owned());
    Progress {
        target: Some(target),
        source: Some(source),
        original,
        artist: names.artist,
        title: Some(title),
        rule: Some(names.rule.unwrap_or_else(|| "manual".into())),
        suggestion: names.suggestion,
        replaces: None,
    }
}

fn rename_stored(
    conn: &mut rusqlite::Connection,
    storage: &StorageRoot,
    job: &Job,
) -> Result<RenameOutcome, SortError> {
    let skip = |conn: &rusqlite::Connection, reason| {
        jobs::complete(conn, job.id, OWNER)?;
        Ok(RenameOutcome::Skipped(reason))
    };
    let video = match job.video_id {
        Some(id) => videos::find(conn, id)?,
        None => None,
    };
    let Some(video) = video.filter(|v| v.status == VideoStatus::Stored) else {
        return skip(conn, "not stored in the library");
    };
    let (Some(artist_id), Some(current)) = (video.artist_id, video.path.clone()) else {
        return skip(conn, "no artist or no file");
    };
    let progress: RenameProgress = serde_json::from_value(job.payload.clone()).unwrap_or_default();

    let target = if storage.to_physical(&current).exists() {
        let artist = artists::get(conn, artist_id)?.name;
        let cfg = settings::load(conn)?;
        let title = video
            .title
            .as_deref()
            .unwrap_or_else(|| naming::strip_extension(current.file_name()));
        let name = naming::sorted_file_name(&artist, title, &extension(current.file_name()), &cfg);
        if same_name_or_numbered(current.file_name(), &name) {
            return skip(conn, "already has the name");
        }
        let wanted = match current.parent() {
            Some(dir) => dir.join(&name)?,
            None => LogicalPath::new(name)?,
        };
        let target = files::free_target(storage, &wanted)?;
        let payload = serde_json::to_value(RenameProgress {
            target: Some(target.clone()),
        })
        .map_err(DbError::from)?;
        jobs::set_payload(conn, job.id, OWNER, &payload)?;
        files::move_file(storage, &current, &target)?;
        target
    } else {
        // A previous attempt may have renamed the file without updating the catalog.
        match progress.target {
            Some(t)
                if storage.to_physical(&t).exists()
                    && videos::find_by_path(conn, &t)?.is_none() =>
            {
                t
            }
            _ => return Err(SortError::Invalid(format!("{current} does not exist"))),
        }
    };

    let tx = conn.transaction()?;
    videos::set_path(&tx, video.id, Some(&target))?;
    jobs::complete(&tx, job.id, OWNER)?;
    tx.commit()?;
    info!(video = %video.id, from = %current, to = %target, "library file renamed");
    Ok(RenameOutcome::Renamed(target))
}

/// Is `current` the name `wanted`, or `wanted` with a collision suffix like ` (2)`?
fn same_name_or_numbered(current: &str, wanted: &str) -> bool {
    if current == wanted {
        return true;
    }
    let stem = naming::strip_extension;
    stem(current)
        .strip_prefix(stem(wanted))
        .and_then(|rest| rest.strip_prefix(" (")?.strip_suffix(')'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn remove_empty_dir(dir: &Path) -> std::io::Result<()> {
    if std::fs::read_dir(dir)?.next().is_none() {
        std::fs::remove_dir(dir)?;
    }
    Ok(())
}

/// Lowercase extension of a file name, empty if there is none.
fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remux::testing::{MockRemuxTools, Mode, NoRemux};
    use vp_catalog::jobs::NewJob;
    use vp_catalog::videos::{NewVideo, Origin};
    use vp_core::VideoId;
    use vp_core::probe::ProbeInfo;

    fn probe(container: &str) -> ProbeInfo {
        serde_json::from_value(serde_json::json!({
            "container": container,
            "video_codec": "h264",
            "width": 1280,
            "height": 720,
            "hdr": "sdr",
            "duration_s": 60.0,
            "size_bytes": 7,
            "audio_streams": [{"codec": "aac"}],
            "subtitle_streams": []
        }))
        .unwrap()
    }

    struct Env {
        _dir: tempfile::TempDir,
        db: Db,
        storage: StorageRoot,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        storage.ensure_layout().unwrap();
        Env {
            _dir: dir,
            db: Db::open_in_memory().unwrap(),
            storage,
        }
    }

    /// A hashed video in `work/<id>/` with a sort job.
    fn video(env: &Env, name: &str, inbox_relpath: Option<&str>, container: &str) -> VideoId {
        let ext = extension(name);
        env.db
            .call_blocking(|c| {
                let id = videos::insert(
                    c,
                    &NewVideo {
                        origin: Origin::Inbox,
                        original_name: name.into(),
                        inbox_relpath: inbox_relpath.map(str::to_owned),
                        path: None,
                    },
                )?;
                let path = LogicalPath::new(format!("work/{id}/original.{ext}")).unwrap();
                let phys = env.storage.to_physical(&path);
                std::fs::create_dir_all(phys.parent().unwrap()).unwrap();
                std::fs::write(&phys, b"content").unwrap();
                videos::set_path(c, id, Some(&path))?;
                videos::set_probe(c, id, &probe(container), "abc")?;
                videos::set_status(c, id, VideoStatus::Hashed)?;
                jobs::enqueue(c, &NewJob::new(JobKind::Sort, Some(id)))?;
                Ok(id)
            })
            .unwrap()
    }

    /// Adds an artist to the artist list.
    fn artist(env: &Env, name: &str) -> vp_core::ids::ArtistId {
        env.db
            .call_blocking(|c| Ok(artists::find_or_create(c, name)?.0))
            .unwrap()
    }

    fn get(env: &Env, id: VideoId) -> Video {
        env.db.call_blocking(|c| videos::get(c, id)).unwrap()
    }

    #[tokio::test]
    async fn files_by_separator_under_a_known_artist() {
        let env = env();
        let lena = artist(&env, "Lena Muster");
        let id = video(
            &env,
            "Lena Muster - Sommerlied.mp4",
            None,
            "mov,mp4,m4a,3gp,3g2,mj2",
        );
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Stored);
        let path = v.path.unwrap();
        assert_eq!(
            path.as_str(),
            "library/jkl/Lena Muster/Lena Muster - Sommerlied.mp4"
        );
        assert!(env.storage.to_physical(&path).is_file());
        assert_eq!(v.title.as_deref(), Some("Sommerlied"));
        assert_eq!(v.sort_rule.as_deref(), Some("separator"));
        assert_eq!(v.artist_id, Some(lena));
        assert_eq!(v.suggestion, None);
        assert!(!env.storage.root().join(format!("work/{id}")).exists());

        // The same name again gets a suffix and links the existing artist.
        let id2 = video(
            &env,
            "lena muster - Sommerlied.mp4",
            None,
            "mov,mp4,m4a,3gp,3g2,mj2",
        );
        assert!(sorter.run_next().await.unwrap());
        let v2 = get(&env, id2);
        assert_eq!(
            v2.path.unwrap().as_str(),
            "library/jkl/Lena Muster/Lena Muster - Sommerlied (2).mp4"
        );
        assert_eq!(v2.artist_id, v.artist_id);
    }

    fn artist_names(env: &Env) -> Vec<String> {
        let list = env.db.call_blocking(|c| artists::list(c)).unwrap();
        list.into_iter().map(|a| a.name).collect()
    }

    #[tokio::test]
    async fn new_artist_is_only_suggested() {
        let env = env();
        // A video with a suggestion waits for the user even when unsorted videos are rejected.
        env.db
            .call_blocking(|c| {
                settings::save(
                    c,
                    &crate::naming::SorterConfig {
                        unorganized_fallback: false,
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        let a = video(&env, "Lena Muster - Sommerlied.mp4", None, "mov,mp4");
        let b = video(&env, "lena muster - Winterlied.mp4", None, "mov,mp4");
        let bus = EventBus::new(16);
        let mut events = bus.subscribe();
        let sorter = Sorter::new(env.db.clone(), bus, env.storage.clone(), NoRemux);
        assert!(sorter.run_next().await.unwrap());
        assert!(sorter.run_next().await.unwrap());
        assert!(artist_names(&env).is_empty());
        let v = get(&env, a);
        assert_eq!(v.status, VideoStatus::Unorganized);
        assert_eq!(v.artist_id, None);
        assert_eq!(
            v.path.unwrap().as_str(),
            "library/_Unsortiert/Lena Muster - Sommerlied.mp4"
        );
        assert_eq!(
            v.suggestion,
            Some(Suggestion {
                artist: "Lena Muster".into(),
                title: "Sommerlied".into()
            })
        );
        assert!(matches!(
            &events.recv().await.unwrap().kind,
            EventKind::VideoUnorganized { suggested_artist: Some(n), .. } if n == "Lena Muster"
        ));

        // Both spellings are one suggestion; accepting it files both videos.
        let open = env.db.call_blocking(|c| artists::suggestions(c)).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].videos.len(), 2);
        let result = sorter
            .accept_suggestion("Lena Muster", "Lena Muster")
            .await
            .unwrap();
        assert_eq!((result.filed, result.failed.len()), (2, 0));
        assert_eq!(artist_names(&env), ["Lena Muster"]);
        for (id, path) in [
            (a, "library/jkl/Lena Muster/Lena Muster - Sommerlied.mp4"),
            (b, "library/jkl/Lena Muster/Lena Muster - Winterlied.mp4"),
        ] {
            let v = get(&env, id);
            assert_eq!(v.status, VideoStatus::Stored);
            assert_eq!(v.suggestion, None);
            let p = v.path.unwrap();
            assert_eq!(p.as_str(), path);
            assert!(env.storage.to_physical(&p).is_file());
        }
        // Accepting twice does nothing.
        let again = sorter.accept_suggestion("Lena Muster", "Other").await;
        assert_eq!(again.unwrap(), AcceptedSuggestion::default());
        assert_eq!(artist_names(&env), ["Lena Muster"]);
    }

    #[tokio::test]
    async fn suggestion_can_be_accepted_as_an_alias_of_a_known_artist() {
        let env = env();
        let id = video(&env, "Lena M - Lied.mp4", None, "mov,mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        let lena = artist(&env, "Lena Muster");
        env.db
            .call_blocking(|c| artists::add_alias(c, lena, "Lena M"))
            .unwrap();
        sorter.accept_suggestion("Lena M", "Lena M").await.unwrap();
        let v = get(&env, id);
        assert_eq!(v.artist_id, Some(lena));
        assert_eq!(
            v.path.unwrap().as_str(),
            "library/jkl/Lena Muster/Lena Muster - Lied.mp4"
        );
    }

    #[tokio::test]
    async fn new_artist_is_added_when_configured() {
        let env = env();
        env.db
            .call_blocking(|c| {
                settings::save(
                    c,
                    &crate::naming::SorterConfig {
                        auto_add_artists_from_separator: true,
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        let id = video(&env, "Band - Song.mp4", None, "mov,mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        assert_eq!(get(&env, id).status, VideoStatus::Stored);
        assert_eq!(artist_names(&env), ["Band"]);
    }

    #[tokio::test]
    async fn name_without_an_artist_goes_to_unsorted() {
        let env = env();
        let id = video(
            &env,
            "Some clip.mp4",
            Some("Downloads/Some clip.mp4"),
            "mov,mp4",
        );
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Unorganized);
        assert_eq!(
            v.path.unwrap().as_str(),
            "library/_Unsortiert/Some clip.mp4"
        );
        assert_eq!(v.artist_id, None);
    }

    #[tokio::test]
    async fn remuxes_mkv_and_trashes_the_original() {
        let env = env();
        artist(&env, "Band");
        let id = video(&env, "Band - Song.mkv", None, "matroska,webm");
        let tools = MockRemuxTools::for_source(&probe("matroska,webm"));
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            tools,
        );
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Stored);
        let path = v.path.unwrap();
        assert_eq!(path.as_str(), "library/abc/Band/Band - Song.mp4");
        assert_eq!(
            std::fs::read_to_string(env.storage.to_physical(&path)).unwrap(),
            "remuxed"
        );
        assert!(
            env.storage
                .root()
                .join(format!("trash/{id}/original.mkv"))
                .is_file()
        );
        assert!(!env.storage.root().join(format!("staging/{id}")).exists());
    }

    #[tokio::test]
    async fn failed_remux_files_the_original_container() {
        let env = env();
        artist(&env, "Band");
        let id = video(&env, "Band - Song.mkv", None, "matroska,webm");
        let tools = MockRemuxTools::for_source(&probe("matroska,webm"));
        tools.set_remux(Mode::Fail("broken".into()));
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            tools,
        );
        assert!(sorter.run_next().await.unwrap());
        assert_eq!(sorter.tools.remuxes(), 1);
        let v = get(&env, id);
        assert_eq!(v.path.unwrap().as_str(), "library/abc/Band/Band - Song.mkv");
    }

    #[tokio::test]
    async fn missing_tools_retry_later() {
        let env = env();
        let id = video(&env, "Band - Song.mkv", None, "matroska,webm");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        assert_eq!(get(&env, id).status, VideoStatus::Hashed);
        let job = env
            .db
            .call_blocking(|c| jobs::active_job(c, JobKind::Sort, id))
            .unwrap();
        assert!(job.is_some(), "queued for a retry");
    }

    #[tokio::test]
    async fn retry_after_the_move_finishes_the_catalog_update() {
        let env = env();
        artist(&env, "Band");
        let id = video(&env, "Band - Song.mp4", None, "mov,mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        // Simulate a crash right after the move: plan, move, then hand the job back.
        let job = env
            .db
            .call_blocking(|c| {
                jobs::claim(
                    c,
                    JobKind::Sort,
                    OWNER,
                    chrono::Duration::seconds(60),
                    Utc::now(),
                )
            })
            .unwrap()
            .unwrap();
        let v = get(&env, id);
        let progress = sorter.plan(&job, &v, None).await.unwrap().unwrap();
        files::move_file(
            &env.storage,
            progress.source.as_ref().unwrap(),
            progress.target.as_ref().unwrap(),
        )
        .unwrap();
        env.db
            .call_blocking(|c| jobs::release(c, job.id, OWNER))
            .unwrap();
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Stored);
        assert_eq!(v.path.unwrap().as_str(), "library/abc/Band/Band - Song.mp4");
    }

    /// Gives the sort job of `new` the names of `old` and removes the file of `old`, like
    /// the duplicate decision does.
    fn replace(env: &Env, new: VideoId, old: VideoId) {
        env.db
            .call_blocking(|c| {
                let v = videos::get(c, old)?;
                let names = ReplacedNames::of(c, &v)?;
                std::fs::remove_file(env.storage.to_physical(v.path.as_ref().unwrap())).unwrap();
                videos::set_path(c, old, None)?;
                jobs::cancel_for_video(c, old)?;
                jobs::cancel_for_video(c, new)?;
                let job = NewJob::new(JobKind::Sort, Some(new))
                    .payload(serde_json::json!({ "replaces": names }));
                jobs::enqueue(c, &job)?;
                Ok(())
            })
            .unwrap();
    }

    #[tokio::test]
    async fn a_replacement_keeps_the_name_of_the_original() {
        let env = env();
        let band = artist(&env, "Band");
        artist(&env, "Other");
        let old = stored(&env, band, "Song", "My own name (2).avi");
        let new = video(&env, "Other - x264 rip.mkv", None, "matroska,webm");
        replace(&env, new, old);
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            MockRemuxTools::for_source(&probe("matroska,webm")),
        );
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, new);
        assert_eq!(v.status, VideoStatus::Stored);
        assert_eq!(path(&env, new), "library/abc/Band/My own name (2).mp4");
        assert!(env.storage.to_physical(&v.path.unwrap()).is_file());
        assert_eq!(v.artist_id, Some(band));
        assert_eq!(v.title.as_deref(), Some("Song"));
        assert_eq!(v.sort_rule.as_deref(), Some("separator"));
    }

    #[tokio::test]
    async fn a_replacement_that_is_not_remuxed_keeps_its_extension() {
        let env = env();
        let band = artist(&env, "Band");
        let old = stored(&env, band, "Song", "Band - Song.mp4");
        let new = video(&env, "rip.mkv", None, "matroska,webm");
        replace(&env, new, old);
        let tools = MockRemuxTools::for_source(&probe("matroska,webm"));
        tools.set_remux(Mode::Fail("broken".into()));
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            tools,
        );
        assert!(sorter.run_next().await.unwrap());
        assert_eq!(path(&env, new), "library/abc/Band/Band - Song.mkv");
    }

    #[tokio::test]
    async fn a_replacement_of_an_unsorted_video_stays_unsorted_with_its_suggestion() {
        let env = env();
        artist(&env, "Band");
        let old = video(&env, "New One - Clip.mp4", None, "mov,mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        // Rejecting unsorted videos does not reject the replacement.
        env.db
            .call_blocking(|c| {
                settings::save(
                    c,
                    &crate::naming::SorterConfig {
                        unorganized_fallback: false,
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        let new = video(&env, "rip.mp4", None, "mov,mp4");
        replace(&env, new, old);
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, new);
        assert_eq!(v.status, VideoStatus::Unorganized);
        assert_eq!(path(&env, new), "library/_Unsortiert/New One - Clip.mp4");
        assert_eq!(v.suggestion.unwrap().artist, "New One");
    }

    #[tokio::test]
    async fn a_replacement_of_a_video_outside_the_library_uses_its_inbox_name() {
        let env = env();
        artist(&env, "Band");
        let old = video(&env, "Band - Song.mp4", None, "mov,mp4");
        let new = video(&env, "rip.mp4", None, "mov,mp4");
        replace(&env, new, old);
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        assert_eq!(path(&env, new), "library/abc/Band/Band - Song.mp4");
    }

    #[tokio::test]
    async fn an_imported_replacement_moves_to_the_place_of_the_original() {
        let env = env();
        let band = artist(&env, "Band");
        let old = stored(&env, band, "Song", "Band - Song.mp4");
        let new = stored(&env, band, "Copy", "Copy.mkv");
        env.db
            .call_blocking(|c| {
                c.execute("UPDATE videos SET origin = 'import' WHERE id = ?1", [new.0])?;
                videos::set_status(c, new, VideoStatus::Hashed)
            })
            .unwrap();
        replace(&env, new, old);
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, new);
        assert_eq!(v.status, VideoStatus::Stored);
        assert_eq!(v.title.as_deref(), Some("Song"));
        assert_eq!(path(&env, new), "library/abc/Band/Band - Song.mkv");
        assert!(
            !env.storage
                .root()
                .join("library/abc/Band/Copy.mkv")
                .exists()
        );
    }

    #[tokio::test]
    async fn assign_moves_unsorted_videos_and_refiles() {
        let env = env();
        let id = video(&env, "clip.mp4", None, "mov,mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        assert_eq!(get(&env, id).status, VideoStatus::Unorganized);
        let p = sorter
            .assign(id, Some("Die Band".into()), "Ein Lied".into())
            .await
            .unwrap();
        assert_eq!(p.as_str(), "library/def/Die Band/Die Band - Ein Lied.mp4");
        assert!(env.storage.to_physical(&p).is_file());
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Stored);
        assert_eq!(v.sort_rule.as_deref(), Some("manual"));
        // Without an artist.
        let p = sorter.assign(id, None, "Ein Lied".into()).await.unwrap();
        assert_eq!(p.as_str(), "library/_Ohne Künstler/Ein Lied.mp4");
        // Rename the artist and re-file.
        sorter
            .assign(id, Some("Band".into()), "Lied".into())
            .await
            .unwrap();
        let artist = get(&env, id).artist_id.unwrap();
        env.db
            .call_blocking(|c| artists::rename(c, artist, "The Band"))
            .unwrap();
        let p = sorter.refile_current(id).await.unwrap();
        assert_eq!(p.as_str(), "library/tuv/The Band/The Band - Lied.mp4");
        // Same place again: nothing moves.
        assert_eq!(sorter.refile_current(id).await.unwrap(), p);
    }

    /// A stored video in the library under a name without the artist, with a rename job.
    fn stored(env: &Env, artist_id: vp_core::ids::ArtistId, title: &str, file: &str) -> VideoId {
        let id = video(env, "x.mp4", None, "mov,mp4");
        let path = LogicalPath::new(format!("library/abc/Band/{file}")).unwrap();
        let phys = env.storage.to_physical(&path);
        std::fs::create_dir_all(phys.parent().unwrap()).unwrap();
        std::fs::write(phys, title).unwrap();
        env.db
            .call_blocking(|c| {
                jobs::cancel_for_video(c, id)?;
                let stored = VideoStatus::Stored;
                videos::set_sorted(c, id, stored, &path, Some(artist_id), title, "separator")?;
                jobs::enqueue(c, &NewJob::new(JobKind::Rename, Some(id)))?;
                Ok(id)
            })
            .unwrap()
    }

    fn path(env: &Env, id: VideoId) -> String {
        get(env, id).path.unwrap().as_str().to_owned()
    }

    #[tokio::test]
    async fn rename_jobs_add_the_artist_to_existing_files() {
        let env = env();
        let band = artist(&env, "Band");
        let a = stored(&env, band, "Song", "Song.mp4");
        let b = stored(&env, band, "Song", "Song (2).mkv");
        let c = stored(&env, band, "Song", "Song (3).mp4");
        let named = stored(&env, band, "Live", "Band - Live (2).mp4");
        let prefixed = stored(&env, band, "band - Other", "band - Other.mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        while sorter.run_next().await.unwrap() {}
        for (id, expected, content) in [
            (a, "library/abc/Band/Band - Song.mp4", "Song"),
            (b, "library/abc/Band/Band - Song.mkv", "Song"),
            (c, "library/abc/Band/Band - Song (2).mp4", "Song"),
            (named, "library/abc/Band/Band - Live (2).mp4", "Live"),
            (
                prefixed,
                "library/abc/Band/band - Other.mp4",
                "band - Other",
            ),
        ] {
            assert_eq!(path(&env, id), expected);
            let phys = env.storage.root().join(expected);
            assert_eq!(std::fs::read_to_string(phys).unwrap(), content);
        }
        let v = get(&env, a);
        assert_eq!(v.title.as_deref(), Some("Song"));
        assert_eq!(v.sort_rule.as_deref(), Some("separator"));
        let folder = env.storage.root().join("library/abc/Band");
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 5);
        let open = env.db.call_blocking(|c| jobs::counts(c)).unwrap();
        assert!(open.is_empty(), "{open:?}");
    }

    #[tokio::test]
    async fn rename_job_recovers_after_a_crash_and_reports_missing_files() {
        let env = env();
        let band = artist(&env, "Band");
        let moved = stored(&env, band, "Song", "Song.mp4");
        let missing = stored(&env, band, "Gone", "Gone.mp4");
        let root = env.storage.root();
        // The file was renamed, but the catalog update is missing.
        let target = "library/abc/Band/Band - Song.mp4";
        std::fs::rename(root.join("library/abc/Band/Song.mp4"), root.join(target)).unwrap();
        std::fs::remove_file(root.join("library/abc/Band/Gone.mp4")).unwrap();
        env.db
            .call_blocking(|c| {
                c.execute(
                    "UPDATE jobs SET payload = ?2 WHERE video_id = ?1 AND kind = 'rename'",
                    rusqlite::params![moved.0, format!(r#"{{"target":"{target}"}}"#)],
                )?;
                Ok(())
            })
            .unwrap();
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        while sorter.run_next().await.unwrap() {}
        assert_eq!(path(&env, moved), target);
        assert_eq!(path(&env, missing), "library/abc/Band/Gone.mp4");
        let job = env
            .db
            .call_blocking(|c| {
                let id = jobs::active_job(c, JobKind::Rename, missing)?.unwrap();
                jobs::get(c, id)
            })
            .unwrap();
        assert!(job.last_error.unwrap().contains("does not exist"));
    }

    #[tokio::test]
    async fn reject_without_fallback() {
        let env = env();
        env.db
            .call_blocking(|c| {
                settings::save(
                    c,
                    &crate::naming::SorterConfig {
                        unorganized_fallback: false,
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        let id = video(&env, "clip.mp4", None, "mov,mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Rejected);
        assert_eq!(
            v.path.unwrap().as_str(),
            format!("rejected/{id}/original.mp4")
        );
    }
}
