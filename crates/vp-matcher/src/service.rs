//! The match job: checks hashed videos against the index one at a time.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use vp_catalog::duplicates::{self, NewDuplicate};
use vp_catalog::jobs::{self, Job, JobKind, NewJob};
use vp_catalog::videos::{self, VideoStatus};
use vp_catalog::{Db, DbError, frames};
use vp_core::VideoId;
use vp_core::events::{EventBus, EventKind};

use crate::index::{Code, IndexError};
use crate::matcher::{Match, Matcher, Stats};
use crate::settings::{self, MatchSettings};

/// Lease owner of match jobs.
pub const OWNER: &str = "matcher";
const LEASE: Duration = Duration::from_secs(600);
const RETRY_BACKOFF: chrono::Duration = chrono::Duration::seconds(30);
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum MatchError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Index(#[from] IndexError),
    #[error("matcher task panicked")]
    Join,
}

struct Loaded {
    profile: String,
    matcher: Matcher,
}

/// Owns the in-memory index and runs match jobs.
pub struct MatchService {
    db: Db,
    bus: EventBus,
    state: Mutex<Option<Loaded>>,
    wake: Notify,
}

impl std::fmt::Debug for MatchService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatchService").finish_non_exhaustive()
    }
}

/// What the match job decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Skipped: the video is gone, not hashed or already matched.
    Skipped(&'static str),
    Unique,
    Duplicates(Vec<Match>),
}

impl MatchService {
    pub fn new(db: Db, bus: EventBus) -> Arc<Self> {
        Arc::new(Self {
            db,
            bus,
            state: Mutex::new(None),
            wake: Notify::new(),
        })
    }

    /// Wakes the job loop (a match job was queued).
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Index statistics, `None` before the first build.
    pub fn stats(&self) -> Option<Stats> {
        self.lock().as_ref().map(|l| l.matcher.stats())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Loaded>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Builds the index from the catalog: every matched video with frames of `profile`.
    pub async fn rebuild(&self, profile: &str) -> Result<Stats, MatchError> {
        let started = Instant::now();
        let profile_owned = profile.to_owned();
        let (settings, videos, exceptions) = self
            .db
            .call(move |c| {
                Ok((
                    settings::load(c)?,
                    frames::indexed_videos(c, &profile_owned)?,
                    duplicates::exceptions(c)?,
                ))
            })
            .await?;
        let mut matcher = Matcher::new(settings.index, settings.compact_ratio)?;
        for v in videos {
            let id = v.id;
            let rows = self.db.call(move |c| frames::load(c, id)).await?;
            let (codes, qualities) = split(&rows);
            matcher.add(v.id, &v.sha256, &codes, &qualities)?;
        }
        for (a, b) in exceptions {
            matcher.add_exception(a, b);
        }
        let stats = matcher.stats();
        info!(
            profile,
            videos = stats.videos,
            frames = stats.frames,
            memory_mb = stats.memory_bytes / (1 << 20),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "duplicate index built"
        );
        *self.lock() = Some(Loaded {
            profile: profile.to_owned(),
            matcher,
        });
        Ok(stats)
    }

    /// Removes a video from the index (replaced, discarded, trashed).
    pub fn remove_video(&self, video: VideoId) -> Result<(), MatchError> {
        if let Some(l) = self.lock().as_mut() {
            l.matcher.remove(video)?;
        }
        Ok(())
    }

    /// Records that two videos are not duplicates of each other.
    pub async fn add_exception(&self, a: VideoId, b: VideoId) -> Result<(), MatchError> {
        self.db
            .call(move |c| duplicates::add_exception(c, a, b))
            .await?;
        if let Some(l) = self.lock().as_mut() {
            l.matcher.add_exception(a, b);
        }
        Ok(())
    }

    /// Runs match jobs until `shutdown`, strictly one at a time. Builds the index first for
    /// the active hash profile.
    pub async fn run(self: Arc<Self>, profile: String, shutdown: CancellationToken) {
        while !shutdown.is_cancelled() {
            match self.rebuild(&profile).await {
                Ok(_) => break,
                Err(e) => {
                    warn!(error = %e, "building the duplicate index failed; retrying");
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                    }
                }
            }
        }
        let waker = self.clone();
        let mut events = self.bus.subscribe();
        let listener = tokio::spawn(async move {
            while let Ok(e) = events.recv().await {
                if matches!(e.kind, EventKind::VideoHashed { .. }) {
                    waker.wake();
                }
            }
        });
        while !shutdown.is_cancelled() {
            match self.run_next().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => warn!(error = %e, "match queue error"),
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(POLL) => {}
            }
        }
        listener.abort();
    }

    /// Claims and runs the next match job. `false` if none was ready.
    pub async fn run_next(&self) -> Result<bool, MatchError> {
        let lease = chrono::Duration::from_std(LEASE).expect("lease fits");
        let Some(job) = self
            .db
            .call(move |c| jobs::claim(c, JobKind::Match, OWNER, lease, Utc::now()))
            .await?
        else {
            return Ok(false);
        };
        let id = job.id;
        match self.handle(&job).await {
            Ok(_) => {}
            Err(e) => {
                let msg = e.to_string();
                warn!(job = %id, video = ?job.video_id, error = %msg, "match job failed");
                self.db
                    .call(move |c| jobs::fail(c, id, OWNER, &msg, true, RETRY_BACKOFF, Utc::now()))
                    .await?;
            }
        }
        Ok(true)
    }

    /// Runs one claimed match job and completes it. Idempotent: a video that was already
    /// matched is skipped, and adding it to the index again changes nothing.
    pub async fn handle(&self, job: &Job) -> Result<Outcome, MatchError> {
        let job_id = job.id;
        let Some(video_id) = job.video_id else {
            self.db
                .call(move |c| jobs::complete(c, job_id, OWNER))
                .await?;
            return Ok(Outcome::Skipped("no video"));
        };
        let video = self.db.call(move |c| videos::find(c, video_id)).await?;
        let skip = match &video {
            None => Some("video is gone"),
            Some(v) if v.matched_at.is_some() => Some("already matched"),
            Some(v)
                if matches!(
                    v.status,
                    VideoStatus::Rejected | VideoStatus::Replaced | VideoStatus::Discarded
                ) =>
            {
                Some("video was removed")
            }
            Some(v) if v.sha256.is_none() || v.hash_profile.is_none() => Some("not hashed"),
            Some(_) => None,
        };
        if let Some(reason) = skip {
            self.db
                .call(move |c| jobs::complete(c, job_id, OWNER))
                .await?;
            return Ok(Outcome::Skipped(reason));
        }
        let video = video.expect("checked above");
        let sha256 = video.sha256.clone().expect("checked above");
        let profile = video.hash_profile.clone().expect("checked above");

        let (settings, rows) = self
            .db
            .call(move |c| Ok((settings::load(c)?, frames::load(c, video_id)?)))
            .await?;
        if self.lock().as_ref().map(|l| l.profile.as_str()) != Some(profile.as_str()) {
            info!(
                profile,
                "hash profile changed; rebuilding the duplicate index"
            );
            self.rebuild(&profile).await?;
        }
        let matches = self.query_and_add(video_id, &sha256, &rows, &settings)?;

        let thresholds = serde_json::to_value(settings.thresholds).map_err(DbError::from)?;
        let found = matches.clone();
        let status = video.status;
        self.db
            .call(move |c| {
                let tx = c.transaction()?;
                for m in &found {
                    duplicates::insert(
                        &tx,
                        &NewDuplicate {
                            video_id,
                            existing_id: m.existing_id,
                            match_type: m.match_type,
                            query_match_pct: m.query_match_pct,
                            target_match_pct: m.target_match_pct,
                            thresholds: thresholds.clone(),
                        },
                    )?;
                }
                videos::set_matched(&tx, video_id)?;
                // New videos wait for a decision or go on to sorting; library videos that are
                // re-hashed keep their place and only get the duplicate records.
                if status == VideoStatus::Hashed {
                    if found.is_empty() {
                        jobs::enqueue(&tx, &NewJob::new(JobKind::Sort, Some(video_id)))?;
                    } else {
                        videos::set_status(&tx, video_id, VideoStatus::Duplicate)?;
                    }
                }
                jobs::complete(&tx, job_id, OWNER)?;
                tx.commit()?;
                Ok(())
            })
            .await?;

        if matches.is_empty() {
            self.bus.publish(Some(video_id), EventKind::VideoUnique);
            Ok(Outcome::Unique)
        } else {
            for m in &matches {
                self.bus.publish(
                    Some(video_id),
                    EventKind::DuplicateDetected {
                        existing_id: m.existing_id,
                        match_type: m.match_type,
                    },
                );
            }
            Ok(Outcome::Duplicates(matches))
        }
    }

    fn query_and_add(
        &self,
        video: VideoId,
        sha256: &str,
        rows: &[frames::Frame],
        settings: &MatchSettings,
    ) -> Result<Vec<Match>, MatchError> {
        let (codes, qualities) = split(rows);
        let mut guard = self.lock();
        let loaded = guard.as_mut().expect("index is built before matching");
        // The full comparison runs only against the few candidates and takes milliseconds; it
        // holds the lock on purpose so matches stay strictly sequential.
        Ok(loaded
            .matcher
            .query_and_add(video, sha256, &codes, &qualities, &settings.thresholds)?)
    }
}

fn split(rows: &[frames::Frame]) -> (Vec<Code>, Vec<u8>) {
    rows.iter().map(|f| (f.hash, f.quality)).unzip()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vp_catalog::frames::Frame;
    use vp_catalog::jobs::JobState;
    use vp_catalog::videos::{NewVideo, Origin};

    const PROFILE: &str = "p1";

    /// A video with a SHA-256.
    fn hashed(c: &rusqlite::Connection, sha: &str) -> VideoId {
        let id = videos::insert(
            c,
            &NewVideo {
                origin: Origin::Inbox,
                original_name: format!("{sha}.mp4"),
                inbox_relpath: None,
                path: None,
            },
        )
        .unwrap();
        c.execute(
            "UPDATE videos SET sha256 = ?2 WHERE id = ?1",
            rusqlite::params![id.0, sha],
        )
        .unwrap();
        id
    }

    /// Frames derived from `seed`; `flip` changes one bit per frame.
    fn frames(seed: u8, flip: bool) -> Vec<Frame> {
        (0..40u8)
            .map(|i| {
                let mut hash = [0u8; 32];
                for (j, b) in hash.iter_mut().enumerate() {
                    *b = seed
                        .wrapping_mul(31)
                        .wrapping_add(i.wrapping_mul(97))
                        .wrapping_add((j as u8).wrapping_mul(13))
                        ^ (i.rotate_left(j as u32 % 8));
                }
                if flip {
                    hash[0] ^= 1;
                }
                Frame {
                    frame_number: i as i64,
                    timestamp_s: i as f64,
                    quality: 90,
                    hash,
                }
            })
            .collect()
    }

    async fn add_video(db: &Db, sha: &'static str, seed: u8, flip: bool) -> VideoId {
        db.call(move |c| {
            let id = hashed(c, sha);
            frames::store(c, id, PROFILE, &frames(seed, flip))?;
            jobs::enqueue(c, &NewJob::new(JobKind::Match, Some(id)))?;
            Ok(id)
        })
        .await
        .unwrap()
    }

    fn flat(db: &Db) {
        let s = MatchSettings {
            index: crate::IndexSpec::Flat,
            ..MatchSettings::default()
        };
        db.call_blocking(|c| settings::save(c, &s)).unwrap();
    }

    #[tokio::test]
    async fn matches_sequentially_and_records_duplicates() {
        let db = Db::open_in_memory().unwrap();
        flat(&db);
        let bus = EventBus::new(64);
        let svc = MatchService::new(db.clone(), bus.clone());
        svc.rebuild(PROFILE).await.unwrap();

        let a = add_video(&db, "aa", 1, false).await;
        let b = add_video(&db, "bb", 1, true).await;
        let c = add_video(&db, "cc", 99, false).await;
        assert!(svc.run_next().await.unwrap());
        assert!(svc.run_next().await.unwrap());
        assert!(svc.run_next().await.unwrap());
        assert!(!svc.run_next().await.unwrap());

        db.call(move |conn| {
            // a and c are unique and go on to sorting.
            for id in [a, c] {
                assert_eq!(videos::get(conn, id)?.status, VideoStatus::Hashed);
                assert!(jobs::active_job(conn, JobKind::Sort, id)?.is_some());
            }
            // b is a perceptual duplicate of a.
            let v = videos::get(conn, b)?;
            assert_eq!(v.status, VideoStatus::Duplicate);
            assert!(v.matched_at.is_some());
            assert!(jobs::active_job(conn, JobKind::Sort, b)?.is_none());
            let d = duplicates::for_video(conn, b)?;
            assert_eq!(d.len(), 1);
            assert_eq!(d[0].existing_id, a);
            assert_eq!(d[0].match_type, vp_core::events::MatchType::Perceptual);
            Ok(())
        })
        .await
        .unwrap();

        // A rebuild from the catalog holds all three videos.
        let stats = svc.rebuild(PROFILE).await.unwrap();
        assert_eq!(stats.videos, 3);

        // An identical file is an exact match.
        let d = add_video(&db, "aa", 1, false).await;
        assert!(svc.run_next().await.unwrap());
        let rows = db.call(move |c| duplicates::for_video(c, d)).await.unwrap();
        assert_eq!(rows[0].match_type, vp_core::events::MatchType::Exact);
        assert_eq!(rows[0].existing_id, a);
    }

    #[tokio::test]
    async fn rerun_is_idempotent_and_exceptions_apply() {
        let db = Db::open_in_memory().unwrap();
        flat(&db);
        let svc = MatchService::new(db.clone(), EventBus::new(8));
        svc.rebuild(PROFILE).await.unwrap();
        let a = add_video(&db, "aa", 5, false).await;
        let b = add_video(&db, "bb", 5, true).await;
        assert!(svc.run_next().await.unwrap());
        svc.add_exception(b, a).await.unwrap();
        assert!(svc.run_next().await.unwrap());
        let status = db
            .call(move |c| Ok(videos::get(c, b)?.status))
            .await
            .unwrap();
        assert_eq!(
            status,
            VideoStatus::Hashed,
            "exception suppresses the match"
        );

        // Delivering the job again (at-least-once) skips the matched video.
        let job = db
            .call(move |c| {
                let id = jobs::enqueue(c, &NewJob::new(JobKind::Match, Some(b)))?;
                jobs::claim_job(c, id, OWNER, chrono::Duration::seconds(60), Utc::now())
            })
            .await
            .unwrap();
        assert_eq!(
            svc.handle(&job).await.unwrap(),
            Outcome::Skipped("already matched")
        );
        let state = db
            .call(move |c| Ok(jobs::get(c, job.id)?.state))
            .await
            .unwrap();
        assert_eq!(state, JobState::Done);
    }
}
