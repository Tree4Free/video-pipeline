//! The sort job: files a unique video into the library.
//!
//! Steps for a video in `work/<id>/`:
//!
//! 1. Artist and title from the original file name ([`naming::analyze`]); a new artist found
//!    by the separator rule is added to the artist list.
//! 2. Remux decision ([`remux::decide`]): an MP4 is filed as is; other containers are remuxed
//!    losslessly into `staging/<id>/` when nothing would be lost, otherwise the original is
//!    filed in its own container.
//! 3. A free target name (` (2)`, ` (3)`, ...) and an atomic move into the library. After a
//!    remux the original goes to the trash.
//!
//! The job is idempotent: the chosen target is stored in the job payload before the move, so a
//! retry after a crash finds the file at the target and only finishes the catalog update.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use vp_catalog::files::{self as cfiles, MoveError, TrashKind};
use vp_catalog::jobs::{self, Job, JobKind};
use vp_catalog::videos::{self, Origin, Video, VideoStatus};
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
}

/// What the sort job did.
#[derive(Debug, Clone, PartialEq)]
pub enum SortOutcome {
    Skipped(&'static str),
    Stored(LogicalPath),
    Unorganized(LogicalPath),
    Rejected,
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

    /// Runs sort jobs one at a time until `shutdown`.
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

    /// Claims and runs the next sort job. `false` if none was ready.
    pub async fn run_next(self: &Arc<Self>) -> Result<bool, SortError> {
        let lease = chrono::Duration::from_std(LEASE).expect("lease fits");
        let Some(job) = self
            .db
            .call(move |c| jobs::claim(c, JobKind::Sort, OWNER, lease, Utc::now()))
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
        let result = self.handle(&job).await;
        keepalive.abort();
        if let Err(e) = result {
            let msg = e.to_string();
            warn!(job = %id, video = ?job.video_id, error = %msg, "sort job failed");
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
            progress = self.plan_in_place(&video).await?;
        } else if progress.target.is_none() {
            match self.plan(job, &video).await? {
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
        })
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
        let rule = if artist.is_some() {
            "manual"
        } else {
            "no_artist"
        };
        self.refile(video_id, artist, Some(title), rule).await
    }

    /// Gives a library video a new title and keeps its artist. A video without an artist
    /// stays where it is filed (`_Unsortiert` or `_Ohne Künstler`) under the new name.
    pub async fn rename(
        &self,
        video_id: vp_core::VideoId,
        title: String,
    ) -> Result<LogicalPath, SortError> {
        let title = vp_core::paths::nfc(title.trim());
        if title.is_empty() {
            return Err(SortError::Invalid("the title is empty".into()));
        }
        let video = self.db.call(move |c| videos::get(c, video_id)).await?;
        let artist = self.artist_name(&video).await?;
        let rule = match (&artist, video.sort_rule.as_deref()) {
            (Some(_), Some(rule)) => rule.to_owned(),
            (Some(_), None) => "manual".to_owned(),
            (None, Some("unorganized")) => "unorganized".to_owned(),
            (None, _) => "no_artist".to_owned(),
        };
        self.refile(video_id, artist, Some(title), &rule).await
    }

    /// Moves a library video to another artist (`None`: no artist) and keeps its title.
    pub async fn move_to_artist(
        &self,
        video_id: vp_core::VideoId,
        artist: Option<String>,
    ) -> Result<LogicalPath, SortError> {
        let artist = artist
            .map(|a| vp_core::paths::nfc(a.trim()))
            .filter(|a| !a.is_empty());
        let rule = if artist.is_some() {
            "manual"
        } else {
            "no_artist"
        };
        self.refile(video_id, artist, None, rule).await
    }

    async fn artist_name(&self, video: &Video) -> Result<Option<String>, SortError> {
        Ok(match video.artist_id {
            Some(id) => Some(self.db.call(move |c| artists::get(c, id)).await?.name),
            None => None,
        })
    }

    /// Moves a library video to the path that its current artist and title give (after an
    /// artist was renamed or merged).
    pub async fn refile_current(
        &self,
        video_id: vp_core::VideoId,
    ) -> Result<LogicalPath, SortError> {
        let video = self.db.call(move |c| videos::get(c, video_id)).await?;
        let artist = self.artist_name(&video).await?;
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
            // Unsorted videos keep their folder; `rule` is only `unorganized` without artist.
            None if rule == "unorganized" => Outcome::Unorganized {
                name: title.clone(),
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
                let status = if r == "unorganized" {
                    VideoStatus::Unorganized
                } else {
                    VideoStatus::Stored
                };
                videos::set_sorted(&tx, video_id, status, &t, artist_id, &ti, &r)?;
                tx.commit()?;
                Ok(added)
            })
            .await?;
        if let Some((artist_id, name)) = added {
            self.bus
                .publish(None, EventKind::ArtistAdded { artist_id, name });
        }
        let event = if rule == "unorganized" {
            EventKind::VideoUnorganized {
                path: target.clone(),
            }
        } else {
            EventKind::VideoStored {
                path: target.clone(),
                artist,
                title,
                rule: rule.to_owned(),
            }
        };
        self.bus.publish(Some(video_id), event);
        Ok(target)
    }

    /// Decides name, container and target and stores them in the job payload. `None` if the
    /// video was rejected instead.
    async fn plan(&self, job: &Job, video: &Video) -> Result<Option<Progress>, SortError> {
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
        let parent = video
            .inbox_relpath
            .as_deref()
            .and_then(|p| p.rsplit_once('/'))
            .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(dir).to_owned());
        let mut input = NameInput::new(&video.original_name);
        if let Some(p) = parent.as_deref() {
            input = input.with_parent(p);
        }
        let outcome = naming::analyze(input, &cfg, &index);

        if matches!(outcome, Outcome::Unorganized { .. }) && !cfg.unorganized_fallback {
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

        let target = LogicalPath::new(outcome.target_path_with_ext(&cfg, &extension))?;
        let target = files::free_target(&self.storage, &target)?;
        let (artist, title, rule) = match &outcome {
            Outcome::Sorted {
                artist,
                title,
                rule,
                new_artist,
                ..
            } => {
                // A new artist from the separator rule is only added when configured;
                // otherwise the video is filed without linking an artist row.
                let artist =
                    (!*new_artist || cfg.auto_add_artists_from_separator).then(|| artist.clone());
                (artist, title.clone(), rule.as_str().to_owned())
            }
            Outcome::Unorganized { name } => (None, name.clone(), "unorganized".to_owned()),
        };
        let progress = Progress {
            target: Some(target),
            source: Some(file_to_place),
            original,
            artist,
            title: Some(title),
            rule: Some(rule),
        };
        let payload = serde_json::to_value(&progress).map_err(DbError::from)?;
        let job_id = job.id;
        self.db
            .call(move |c| jobs::set_payload(c, job_id, OWNER, &payload))
            .await?;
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

    fn get(env: &Env, id: VideoId) -> Video {
        env.db.call_blocking(|c| videos::get(c, id)).unwrap()
    }

    #[tokio::test]
    async fn files_by_separator_and_adds_the_artist() {
        let env = env();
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
        assert_eq!(path.as_str(), "library/jkl/Lena Muster/Sommerlied.mp4");
        assert!(env.storage.to_physical(&path).is_file());
        assert_eq!(v.title.as_deref(), Some("Sommerlied"));
        assert_eq!(v.sort_rule.as_deref(), Some("separator"));
        assert!(v.artist_id.is_some());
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
            "library/jkl/Lena Muster/Sommerlied (2).mp4"
        );
        assert_eq!(v2.artist_id, v.artist_id);
    }

    #[tokio::test]
    async fn unknown_artist_goes_to_unsorted() {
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
        assert_eq!(path.as_str(), "library/abc/Band/Song.mp4");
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
        assert_eq!(v.path.unwrap().as_str(), "library/abc/Band/Song.mkv");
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
        let progress = sorter.plan(&job, &v).await.unwrap().unwrap();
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
        assert_eq!(v.path.unwrap().as_str(), "library/abc/Band/Song.mp4");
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
        assert_eq!(p.as_str(), "library/def/Die Band/Ein Lied.mp4");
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
        assert_eq!(p.as_str(), "library/tuv/The Band/Lied.mp4");
        // Same place again: nothing moves.
        assert_eq!(sorter.refile_current(id).await.unwrap(), p);
    }

    #[tokio::test]
    async fn rename_and_move_keep_the_other_part() {
        let env = env();
        let id = video(&env, "clip.mp4", None, "mov,mp4");
        let sorter = Sorter::new(
            env.db.clone(),
            EventBus::new(16),
            env.storage.clone(),
            NoRemux,
        );
        assert!(sorter.run_next().await.unwrap());
        // An unsorted video stays unsorted when it is renamed.
        let p = sorter.rename(id, " Neuer Name ".into()).await.unwrap();
        assert_eq!(p.as_str(), "library/_Unsortiert/Neuer Name.mp4");
        assert!(env.storage.to_physical(&p).is_file());
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Unorganized);
        assert_eq!(v.title.as_deref(), Some("Neuer Name"));
        assert!(sorter.rename(id, "  ".into()).await.is_err());

        // Moving to an artist keeps the title.
        let p = sorter
            .move_to_artist(id, Some("Die Band".into()))
            .await
            .unwrap();
        assert_eq!(p.as_str(), "library/def/Die Band/Neuer Name.mp4");
        let v = get(&env, id);
        assert_eq!(v.status, VideoStatus::Stored);
        assert_eq!(v.sort_rule.as_deref(), Some("manual"));

        // Renaming keeps the artist.
        let p = sorter.rename(id, "Lied".into()).await.unwrap();
        assert_eq!(p.as_str(), "library/def/Die Band/Lied.mp4");
        assert_eq!(get(&env, id).artist_id, v.artist_id);

        // Another artist, then none.
        let p = sorter
            .move_to_artist(id, Some("Anna".into()))
            .await
            .unwrap();
        assert_eq!(p.as_str(), "library/abc/Anna/Lied.mp4");
        let p = sorter.move_to_artist(id, None).await.unwrap();
        assert_eq!(p.as_str(), "library/_Ohne Künstler/Lied.mp4");
        let p = sorter.rename(id, "Lied 2".into()).await.unwrap();
        assert_eq!(p.as_str(), "library/_Ohne Künstler/Lied 2.mp4");
        assert_eq!(get(&env, id).sort_rule.as_deref(), Some("no_artist"));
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
