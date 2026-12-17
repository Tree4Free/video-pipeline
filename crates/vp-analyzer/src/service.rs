//! The analyzer: inbox loop, probe job and the duplicate step.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use vp_catalog::duplicates;
use vp_catalog::files::{self as cfiles, MoveError};
use vp_catalog::jobs::{self, Job, JobKind, NewJob};
use vp_catalog::videos::{self, NewVideo, Origin, VideoStatus};
use vp_catalog::{Db, DbError};
use vp_core::VideoId;
use vp_core::events::{EventBus, EventKind, RejectReason};
use vp_core::files::{self, FileError};
use vp_core::naming::sanitize_file_name;
use vp_core::paths::{LogicalPath, PathError, StorageRoot};
use vp_core::probe::{FfprobeRunner, ProbeError, Prober};
use vp_hasher::Hasher;

use crate::inbox::{self, InboxFile, Rules, Stability};
use crate::quality;
use crate::settings::{self, AnalyzerSettings};

/// Lease owner of probe jobs.
pub const OWNER: &str = "analyzer";
const LEASE: chrono::Duration = chrono::Duration::seconds(600);
const RETRY_BACKOFF: chrono::Duration = chrono::Duration::seconds(30);
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum AnalyzeError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Move(#[from] MoveError),
    #[error(transparent)]
    File(#[from] FileError),
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("ffprobe unavailable: {0}")]
    ToolUnavailable(String),
    #[error("{0}")]
    Invalid(String),
}

impl From<rusqlite::Error> for AnalyzeError {
    fn from(e: rusqlite::Error) -> Self {
        AnalyzeError::Db(e.into())
    }
}

fn db_err(e: MoveError) -> DbError {
    match e {
        MoveError::Db(e) => e,
        MoveError::File(e) => DbError::Conflict(e.to_string()),
    }
}

/// Shared state of the analyzer.
pub struct Analyzer {
    pub(crate) db: Db,
    pub(crate) bus: EventBus,
    pub(crate) storage: StorageRoot,
    pub(crate) hasher: Hasher,
    pub(crate) matcher: Arc<vp_matcher::MatchService>,
    prober: Prober<FfprobeRunner>,
    /// Protected inbox folders from the environment.
    extra_protected: Vec<String>,
    stability: Mutex<Stability>,
    wake_probe: Notify,
    wake_decide: Notify,
}

impl std::fmt::Debug for Analyzer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Analyzer").finish_non_exhaustive()
    }
}

impl Analyzer {
    pub fn new(
        db: Db,
        bus: EventBus,
        storage: StorageRoot,
        hasher: Hasher,
        matcher: Arc<vp_matcher::MatchService>,
        prober: Prober<FfprobeRunner>,
        extra_protected: Vec<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            bus,
            storage,
            hasher,
            matcher,
            prober,
            extra_protected,
            stability: Mutex::new(Stability::default()),
            wake_probe: Notify::new(),
            wake_decide: Notify::new(),
        })
    }

    pub async fn settings(&self) -> Result<AnalyzerSettings, DbError> {
        self.db.call(|c| settings::load(c)).await
    }

    /// Starts the inbox loop, the probe loop and the duplicate step.
    pub fn spawn(
        self: &Arc<Self>,
        shutdown: CancellationToken,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        vec![
            tokio::spawn(self.clone().run_inbox(shutdown.clone())),
            tokio::spawn(self.clone().run_probe(shutdown.clone())),
            tokio::spawn(self.clone().run_decide(shutdown)),
        ]
    }

    // ------------------------------------------------------------------ inbox

    async fn run_inbox(self: Arc<Self>, shutdown: CancellationToken) {
        loop {
            let interval = match self.scan_once().await {
                Ok(i) => i,
                Err(e) => {
                    warn!(error = %e, "inbox scan failed");
                    Duration::from_secs(30)
                }
            };
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(interval) => {}
            }
        }
    }

    /// Scans the inbox once and ingests the stable files. Returns the scan interval.
    pub async fn scan_once(self: &Arc<Self>) -> Result<Duration, AnalyzeError> {
        let s = self.settings().await?;
        let this = self.clone();
        let inbox_settings = s.inbox.clone();
        let stable = tokio::task::spawn_blocking(move || {
            let rules = Rules::new(&inbox_settings, &this.extra_protected);
            let cleanup = (inbox_settings.cleanup_empty_dirs_after_s > 0)
                .then(|| Duration::from_secs(inbox_settings.cleanup_empty_dirs_after_s));
            let mut state = this.stability.lock().unwrap_or_else(|e| e.into_inner());
            inbox::scan(
                &this.storage.root().join("inbox"),
                &rules,
                &mut state,
                Duration::from_secs(inbox_settings.stability_period_s),
                cleanup,
                Instant::now(),
            )
        })
        .await
        .map_err(|e| AnalyzeError::Invalid(format!("inbox scan task: {e}")))?;
        for file in stable {
            if let Err(e) = self.ingest(&file).await {
                warn!(file = %file.relpath, error = %e, "ingest failed; retrying with the next scan");
            }
        }
        Ok(Duration::from_secs(s.inbox.scan_interval_s.max(1)))
    }

    /// Takes a stable inbox file over: creates the video and moves the file to `work/<id>/`.
    pub async fn ingest(&self, file: &InboxFile) -> Result<VideoId, AnalyzeError> {
        let relpath = file.relpath.clone();
        let original_name = relpath.rsplit('/').next().unwrap_or(&relpath).to_owned();
        let name = original_name.clone();
        let rel = relpath.clone();
        // A crash between creating the row and moving the file leaves a row without a path:
        // reuse it instead of creating a second video.
        let video_id = self
            .db
            .call(move |c| {
                let existing: Option<i64> = c
                    .query_row(
                        "SELECT id FROM videos WHERE status = 'INGESTED' AND path IS NULL \
                         AND inbox_relpath = ?1 ORDER BY id LIMIT 1",
                        params![rel],
                        |r| r.get(0),
                    )
                    .optional()?;
                match existing {
                    Some(id) => Ok(VideoId(id)),
                    None => videos::insert(
                        c,
                        &NewVideo {
                            origin: Origin::Inbox,
                            original_name: name,
                            inbox_relpath: Some(rel),
                            path: None,
                        },
                    ),
                }
            })
            .await?;
        let ext = extension(&original_name);
        let file_name = if ext.is_empty() {
            "original".to_owned()
        } else {
            format!("original.{ext}")
        };
        let target =
            LogicalPath::from_segments(["work", video_id.0.to_string().as_str(), &file_name])?;
        files::move_physical(
            &file.physical,
            &self.storage.to_physical(&target),
            &format!("inbox/{relpath}"),
            target.as_str(),
        )?;
        let t = target.clone();
        self.db
            .call(move |c| {
                videos::set_path(c, video_id, Some(&t))?;
                jobs::enqueue(c, &NewJob::new(JobKind::Probe, Some(video_id)))?;
                Ok(())
            })
            .await?;
        info!(video = %video_id, file = %relpath, "ingested");
        self.bus.publish(
            Some(video_id),
            EventKind::VideoIngested {
                original_name,
                inbox_path: LogicalPath::new(format!("inbox/{relpath}"))?,
                path: target,
            },
        );
        self.wake_probe.notify_one();
        Ok(video_id)
    }

    // ------------------------------------------------------------------ probe

    async fn run_probe(self: Arc<Self>, shutdown: CancellationToken) {
        while !shutdown.is_cancelled() {
            match self.probe_next().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => warn!(error = %e, "probe queue error"),
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.wake_probe.notified() => {}
                _ = tokio::time::sleep(POLL) => {}
            }
        }
    }

    /// Claims and runs the next probe job. `false` if none was ready.
    pub async fn probe_next(&self) -> Result<bool, AnalyzeError> {
        let Some(job) = self
            .db
            .call(|c| jobs::claim(c, JobKind::Probe, OWNER, LEASE, Utc::now()))
            .await?
        else {
            return Ok(false);
        };
        let id = job.id;
        if let Err(e) = self.probe_job(&job).await {
            let msg = e.to_string();
            warn!(job = %id, video = ?job.video_id, error = %msg, "probe job failed");
            self.db
                .call(move |c| jobs::fail(c, id, OWNER, &msg, true, RETRY_BACKOFF, Utc::now()))
                .await?;
        }
        Ok(true)
    }

    async fn probe_job(&self, job: &Job) -> Result<(), AnalyzeError> {
        let job_id = job.id;
        let complete = || async {
            self.db
                .call(move |c| jobs::complete(c, job_id, OWNER))
                .await
        };
        let Some(video_id) = job.video_id else {
            return Ok(complete().await?);
        };
        let video = self.db.call(move |c| videos::find(c, video_id)).await?;
        let Some(video) =
            video.filter(|v| matches!(v.status, VideoStatus::Ingested | VideoStatus::Imported))
        else {
            return Ok(complete().await?);
        };
        // Imported videos come from the existing library: the import already picked them by
        // extension, and they are kept even when shorter than the inbox minimum.
        let imported = video.status == VideoStatus::Imported;
        let path = video
            .path
            .clone()
            .ok_or_else(|| AnalyzeError::Invalid(format!("video {video_id} has no file")))?;
        let settings = self.settings().await?;

        let ext = extension(&video.original_name);
        if !imported
            && !settings
                .inbox
                .extensions
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&ext))
        {
            self.reject(
                video_id,
                RejectReason::UnsupportedExtension,
                &format!(".{ext}"),
            )
            .await?;
            return Ok(complete().await?);
        }
        let phys = self.storage.to_physical(&path);
        let probe = match self.prober.probe(&phys).await {
            Ok(p) => p,
            Err(ProbeError::Spawn { .. } | ProbeError::Timeout(_)) => {
                return Err(AnalyzeError::ToolUnavailable("ffprobe".into()));
            }
            Err(ProbeError::NoVideoStream) => {
                self.reject(video_id, RejectReason::NoVideoStream, "no video stream")
                    .await?;
                return Ok(complete().await?);
            }
            Err(e) => {
                self.reject(video_id, RejectReason::ProbeFailed, &e.to_string())
                    .await?;
                return Ok(complete().await?);
            }
        };
        if !imported && probe.duration_s < settings.probe.min_duration_s {
            self.reject(
                video_id,
                RejectReason::TooShort,
                &format!("{:.1} s", probe.duration_s),
            )
            .await?;
            return Ok(complete().await?);
        }
        let sha256 = tokio::task::spawn_blocking(move || files::hash_file(&phys))
            .await
            .map_err(|e| AnalyzeError::Invalid(format!("hash task: {e}")))?
            .map_err(|e| FileError::Io {
                op: "read",
                path: path.to_string(),
                source: e,
            })?;
        let p = probe.clone();
        self.db
            .call(move |c| {
                videos::set_probe(c, video_id, &p, &sha256)?;
                jobs::complete(c, job_id, OWNER)
            })
            .await?;
        self.bus.publish(
            Some(video_id),
            EventKind::VideoProbed {
                duration_s: probe.duration_s,
                width: probe.width,
                height: probe.height,
                video_codec: probe.video_codec.clone(),
            },
        );
        vp_hasher::results::queue_hash(&self.hasher, video_id).await?;
        Ok(())
    }

    /// Rejects a video and publishes the event.
    pub async fn reject(
        &self,
        video_id: VideoId,
        reason: RejectReason,
        detail: &str,
    ) -> Result<(), AnalyzeError> {
        let storage = self.storage.clone();
        let detail = detail.to_owned();
        let event = self
            .db
            .call(move |c| {
                cfiles::reject_video(c, &storage, video_id, reason, &detail).map_err(db_err)
            })
            .await?;
        if let Some(event) = event {
            info!(video = %video_id, reason = reason.as_str(), "rejected");
            self.bus.publish(Some(video_id), event);
        }
        Ok(())
    }

    // ------------------------------------------------------------------ duplicates

    async fn run_decide(self: Arc<Self>, shutdown: CancellationToken) {
        let waker = self.clone();
        let mut events = self.bus.subscribe();
        let listener = tokio::spawn(async move {
            while let Ok(e) = events.recv().await {
                if matches!(e.kind, EventKind::DuplicateDetected { .. }) {
                    waker.wake_decide.notify_one();
                }
            }
        });
        while !shutdown.is_cancelled() {
            if let Err(e) = self.decide_pending().await {
                warn!(error = %e, "duplicate step failed");
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.wake_decide.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
            }
        }
        listener.abort();
    }

    /// Moves new duplicates from `work/` to `duplicates/<id>/` and stores the quality
    /// comparison with the existing videos. Idempotent: only videos still in `work/` are
    /// handled.
    pub async fn decide_pending(&self) -> Result<usize, AnalyzeError> {
        let pending: Vec<i64> = self
            .db
            .call(|c| {
                let mut stmt = c.prepare(
                    "SELECT id FROM videos WHERE status = 'DUPLICATE' AND path LIKE 'work/%' \
                     ORDER BY id",
                )?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<Result<_, _>>()?)
            })
            .await?;
        let settings = self.settings().await?;
        for &id in &pending {
            let video_id = VideoId(id);
            let storage = self.storage.clone();
            let quality = settings.quality.clone();
            self.db
                .call(move |c| {
                    let video = videos::get(c, video_id)?;
                    let tx = c.transaction()?;
                    for d in duplicates::for_video(&tx, video_id)? {
                        let existing = videos::find(&tx, d.existing_id)?;
                        if let (Some(new), Some(old)) =
                            (&video.probe, existing.and_then(|v| v.probe))
                        {
                            let cmp = quality::compare(new, &old, &quality);
                            duplicates::set_comparison(
                                &tx,
                                d.id,
                                cmp.new_is_better,
                                &serde_json::to_value(&cmp)?,
                            )?;
                        }
                    }
                    let from = video.path.clone().expect("selected by path");
                    let (stem, ext) = match video.original_name.rsplit_once('.') {
                        Some((s, e)) if !s.is_empty() => (s, e),
                        _ => (video.original_name.as_str(), ""),
                    };
                    let name = sanitize_file_name(stem, ext);
                    let to = LogicalPath::from_segments([
                        "duplicates",
                        video_id.0.to_string().as_str(),
                        &name,
                    ])
                    .map_err(|e| DbError::Conflict(e.to_string()))?;
                    let to = files::free_target(&storage, &to)
                        .map_err(|e| DbError::Conflict(e.to_string()))?;
                    files::move_file(&storage, &from, &to)
                        .map_err(|e| DbError::Conflict(e.to_string()))?;
                    videos::set_path(&tx, video_id, Some(&to))?;
                    tx.commit()?;
                    let _ = std::fs::remove_dir(storage.root().join("work").join(id.to_string()));
                    Ok(())
                })
                .await?;
            info!(video = %video_id, "duplicate waits for a decision");
        }
        Ok(pending.len())
    }
}

/// Lowercase extension of a file name, empty if there is none.
pub(crate) fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}
