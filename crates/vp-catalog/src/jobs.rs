//! Persistent job queue.
//!
//! Every pipeline step (ingest, probe, hash, match, sort, import) is a job row. Workers
//! claim a job with a lease; a job whose lease expires goes back to the queue, so work
//! survives crashes and restarts (at-least-once). At most one active (queued or running)
//! job exists per kind and video.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use vp_core::{JobId, VideoId};

use crate::{DbError, time};

/// What a job does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// Take over a stable inbox file into `work/<id>/`.
    Ingest,
    /// Run `ffprobe` and SHA-256.
    Probe,
    /// Compute vPDQ frame hashes (local or remote worker).
    Hash,
    /// Search the index for duplicates and decide.
    Match,
    /// File the video into the library.
    Sort,
    /// Give a library file the name that the current naming rules produce.
    Rename,
}

impl JobKind {
    pub const ALL: [JobKind; 6] = [
        JobKind::Ingest,
        JobKind::Probe,
        JobKind::Hash,
        JobKind::Match,
        JobKind::Sort,
        JobKind::Rename,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Ingest => "ingest",
            JobKind::Probe => "probe",
            JobKind::Hash => "hash",
            JobKind::Match => "match",
            JobKind::Sort => "sort",
            JobKind::Rename => "rename",
        }
    }
}

impl fmt::Display for JobKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JobKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        JobKind::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| format!("unknown job kind {s:?}"))
    }
}

/// Lifecycle state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
        }
    }
}

impl FromStr for JobState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => JobState::Queued,
            "running" => JobState::Running,
            "done" => JobState::Done,
            "failed" => JobState::Failed,
            "cancelled" => JobState::Cancelled,
            _ => return Err(format!("unknown job state {s:?}")),
        })
    }
}

/// A job row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: JobId,
    pub kind: JobKind,
    pub video_id: Option<VideoId>,
    pub payload: serde_json::Value,
    pub state: JobState,
    pub priority: i64,
    pub attempts: i64,
    pub max_attempts: i64,
    pub run_after: DateTime<Utc>,
    pub lease_owner: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Parameters of a new job.
#[derive(Debug, Clone)]
pub struct NewJob {
    pub kind: JobKind,
    pub video_id: Option<VideoId>,
    pub payload: serde_json::Value,
    pub priority: i64,
    pub max_attempts: i64,
}

impl NewJob {
    pub fn new(kind: JobKind, video_id: Option<VideoId>) -> Self {
        Self {
            kind,
            video_id,
            payload: serde_json::json!({}),
            priority: 0,
            max_attempts: 3,
        }
    }

    pub fn payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }

    pub fn priority(mut self, priority: i64) -> Self {
        self.priority = priority;
        self
    }

    pub fn max_attempts(mut self, max_attempts: i64) -> Self {
        self.max_attempts = max_attempts.max(1);
        self
    }
}

const COLUMNS: &str = "id, kind, video_id, payload, state, priority, attempts, max_attempts, \
    run_after, lease_owner, lease_expires_at, last_error, created_at";

fn parse_err(msg: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, msg.into())
}

fn ts(s: String) -> Result<DateTime<Utc>, rusqlite::Error> {
    time::parse(&s).ok_or_else(|| parse_err(format!("invalid timestamp {s:?}")))
}

fn from_row(row: &Row<'_>) -> Result<Job, rusqlite::Error> {
    let kind: String = row.get(1)?;
    let payload: String = row.get(3)?;
    let state: String = row.get(4)?;
    Ok(Job {
        id: JobId(row.get(0)?),
        kind: kind.parse().map_err(parse_err)?,
        video_id: row.get::<_, Option<i64>>(2)?.map(VideoId),
        payload: serde_json::from_str(&payload).map_err(|e| parse_err(e.to_string()))?,
        state: state.parse().map_err(parse_err)?,
        priority: row.get(5)?,
        attempts: row.get(6)?,
        max_attempts: row.get(7)?,
        run_after: ts(row.get(8)?)?,
        lease_owner: row.get(9)?,
        lease_expires_at: row.get::<_, Option<String>>(10)?.map(ts).transpose()?,
        last_error: row.get(11)?,
        created_at: ts(row.get(12)?)?,
    })
}

/// Queues a job. If an active job of the same kind exists for the video, its id is
/// returned instead and nothing is inserted (idempotent).
pub fn enqueue(conn: &Connection, job: &NewJob) -> Result<JobId, DbError> {
    if let Some(video_id) = job.video_id
        && let Some(id) = active_job(conn, job.kind, video_id)?
    {
        return Ok(id);
    }
    let now = time::now();
    conn.execute(
        "INSERT INTO jobs (kind, video_id, payload, state, priority, max_attempts, run_after, \
         created_at, updated_at) VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?6, ?6)",
        params![
            job.kind.as_str(),
            job.video_id.map(|v| v.0),
            serde_json::to_string(&job.payload)?,
            job.priority,
            job.max_attempts,
            now,
        ],
    )?;
    Ok(JobId(conn.last_insert_rowid()))
}

/// Id of the active (queued or running) job of `kind` for a video.
pub fn active_job(
    conn: &Connection,
    kind: JobKind,
    video_id: VideoId,
) -> Result<Option<JobId>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id FROM jobs WHERE kind = ?1 AND video_id = ?2 \
             AND state IN ('queued', 'running')",
            params![kind.as_str(), video_id.0],
            |r| r.get(0).map(JobId),
        )
        .optional()?)
}

pub fn get(conn: &Connection, id: JobId) -> Result<Job, DbError> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM jobs WHERE id = ?1"),
        [id.0],
        from_row,
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("job {id}")))
}

/// Queued jobs of `kind` that may run at `now`, highest priority first, then oldest.
pub fn ready(
    conn: &Connection,
    kind: JobKind,
    now: DateTime<Utc>,
    limit: usize,
) -> Result<Vec<Job>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM jobs WHERE kind = ?1 AND state = 'queued' AND run_after <= ?2 \
         ORDER BY priority DESC, id LIMIT ?3"
    ))?;
    let rows = stmt.query_map(
        params![kind.as_str(), time::fmt(now), limit as i64],
        from_row,
    )?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Claims the next ready job of `kind` for `owner`.
pub fn claim(
    conn: &mut Connection,
    kind: JobKind,
    owner: &str,
    lease: Duration,
    now: DateTime<Utc>,
) -> Result<Option<Job>, DbError> {
    let tx = conn.transaction()?;
    let next = ready(&tx, kind, now, 1)?.into_iter().next();
    let claimed = match next {
        Some(job) => Some(claim_in(&tx, job.id, owner, lease, now)?),
        None => None,
    };
    tx.commit()?;
    Ok(claimed)
}

/// Claims a specific queued job for `owner` (used by the hash dispatcher).
pub fn claim_job(
    conn: &mut Connection,
    id: JobId,
    owner: &str,
    lease: Duration,
    now: DateTime<Utc>,
) -> Result<Job, DbError> {
    let tx = conn.transaction()?;
    let job = claim_in(&tx, id, owner, lease, now)?;
    tx.commit()?;
    Ok(job)
}

fn claim_in(
    conn: &Connection,
    id: JobId,
    owner: &str,
    lease: Duration,
    now: DateTime<Utc>,
) -> Result<Job, DbError> {
    let changed = conn.execute(
        "UPDATE jobs SET state = 'running', attempts = attempts + 1, lease_owner = ?2, \
         lease_expires_at = ?3, updated_at = ?4 WHERE id = ?1 AND state = 'queued'",
        params![id.0, owner, time::fmt(now + lease), time::fmt(now)],
    )?;
    if changed == 0 {
        return Err(DbError::Conflict(format!("job {id} is not queued")));
    }
    get(conn, id)
}

/// Checks that `owner` holds the lease of a running job.
fn check_owner(conn: &Connection, id: JobId, owner: &str) -> Result<Job, DbError> {
    let job = get(conn, id)?;
    if job.state != JobState::Running || job.lease_owner.as_deref() != Some(owner) {
        return Err(DbError::Conflict(format!(
            "job {id} is not leased by {owner}"
        )));
    }
    Ok(job)
}

/// Extends the lease of a running job.
pub fn extend_lease(
    conn: &Connection,
    id: JobId,
    owner: &str,
    lease: Duration,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, DbError> {
    check_owner(conn, id, owner)?;
    let expires = now + lease;
    conn.execute(
        "UPDATE jobs SET lease_expires_at = ?2, updated_at = ?3 WHERE id = ?1",
        params![id.0, time::fmt(expires), time::fmt(now)],
    )?;
    Ok(expires)
}

/// Stores progress of a running job in its payload, so a retry can pick up where it stopped.
pub fn set_payload(
    conn: &Connection,
    id: JobId,
    owner: &str,
    payload: &serde_json::Value,
) -> Result<(), DbError> {
    check_owner(conn, id, owner)?;
    conn.execute(
        "UPDATE jobs SET payload = ?2, updated_at = ?3 WHERE id = ?1",
        params![id.0, serde_json::to_string(payload)?, time::now()],
    )?;
    Ok(())
}

/// Marks a running job as done.
pub fn complete(conn: &Connection, id: JobId, owner: &str) -> Result<(), DbError> {
    check_owner(conn, id, owner)?;
    conn.execute(
        "UPDATE jobs SET state = 'done', lease_owner = NULL, lease_expires_at = NULL, \
         last_error = NULL, updated_at = ?2 WHERE id = ?1",
        params![id.0, time::now()],
    )?;
    Ok(())
}

/// Outcome of [`fail`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailOutcome {
    /// Queued again after the backoff.
    Retrying,
    /// Attempts exhausted or not retryable; the job is `failed`.
    Failed,
}

/// Records a failure. Retryable failures with attempts left are queued again after
/// `backoff`; everything else ends the job as `failed`.
pub fn fail(
    conn: &Connection,
    id: JobId,
    owner: &str,
    error: &str,
    retryable: bool,
    backoff: Duration,
    now: DateTime<Utc>,
) -> Result<FailOutcome, DbError> {
    let job = check_owner(conn, id, owner)?;
    let outcome = if retryable && job.attempts < job.max_attempts {
        FailOutcome::Retrying
    } else {
        FailOutcome::Failed
    };
    let (state, run_after) = match outcome {
        FailOutcome::Retrying => ("queued", now + backoff),
        FailOutcome::Failed => ("failed", now),
    };
    conn.execute(
        "UPDATE jobs SET state = ?2, run_after = ?3, lease_owner = NULL, \
         lease_expires_at = NULL, last_error = ?4, updated_at = ?5 WHERE id = ?1",
        params![id.0, state, time::fmt(run_after), error, time::fmt(now)],
    )?;
    Ok(outcome)
}

/// Gives a running job back to the queue without counting the attempt (graceful shutdown
/// of a worker).
pub fn release(conn: &Connection, id: JobId, owner: &str) -> Result<(), DbError> {
    check_owner(conn, id, owner)?;
    conn.execute(
        "UPDATE jobs SET state = 'queued', attempts = MAX(attempts - 1, 0), lease_owner = NULL, \
         lease_expires_at = NULL, updated_at = ?2 WHERE id = ?1",
        params![id.0, time::now()],
    )?;
    Ok(())
}

/// Puts running jobs with an expired lease back into the queue. Returns their ids.
pub fn requeue_expired(conn: &Connection, now: DateTime<Utc>) -> Result<Vec<JobId>, DbError> {
    let now_s = time::fmt(now);
    let mut stmt = conn.prepare_cached(
        "UPDATE jobs SET state = 'queued', lease_owner = NULL, lease_expires_at = NULL, \
         last_error = 'lease expired', updated_at = ?1 \
         WHERE state = 'running' AND lease_expires_at < ?1 RETURNING id",
    )?;
    let ids = stmt.query_map([now_s], |r| r.get(0).map(JobId))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

/// Puts all jobs leased by `owner` back into the queue (worker went away).
pub fn release_owner(conn: &Connection, owner: &str) -> Result<Vec<JobId>, DbError> {
    let mut stmt = conn.prepare_cached(
        "UPDATE jobs SET state = 'queued', attempts = MAX(attempts - 1, 0), lease_owner = NULL, \
         lease_expires_at = NULL, updated_at = ?2 WHERE state = 'running' AND lease_owner = ?1 \
         RETURNING id",
    )?;
    let ids = stmt.query_map(params![owner, time::now()], |r| r.get(0).map(JobId))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

/// Cancels the active jobs of a video. Returns how many were cancelled.
pub fn cancel_for_video(conn: &Connection, video_id: VideoId) -> Result<usize, DbError> {
    Ok(conn.execute(
        "UPDATE jobs SET state = 'cancelled', lease_owner = NULL, lease_expires_at = NULL, \
         updated_at = ?2 WHERE video_id = ?1 AND state IN ('queued', 'running')",
        params![video_id.0, time::now()],
    )?)
}

/// Running jobs, optionally of one kind.
pub fn running(conn: &Connection, kind: Option<JobKind>) -> Result<Vec<Job>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM jobs WHERE state = 'running' AND (?1 IS NULL OR kind = ?1) \
         ORDER BY id"
    ))?;
    let rows = stmt.query_map([kind.map(JobKind::as_str)], from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Number of jobs per kind and state, for the dashboard.
pub fn counts(conn: &Connection) -> Result<Vec<(JobKind, JobState, i64)>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT kind, state, COUNT(*) FROM jobs WHERE state IN ('queued', 'running', 'failed') \
         GROUP BY kind, state ORDER BY kind, state",
    )?;
    let rows = stmt.query_map([], |r| {
        let kind: String = r.get(0)?;
        let state: String = r.get(1)?;
        Ok((
            kind.parse().map_err(parse_err)?,
            state.parse().map_err(parse_err)?,
            r.get(2)?,
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use crate::videos::{self, NewVideo, Origin};

    fn setup() -> (Db, VideoId) {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .call_blocking(|c| {
                videos::insert(
                    c,
                    &NewVideo {
                        origin: Origin::Inbox,
                        original_name: "a.mp4".into(),
                        inbox_relpath: None,
                        path: None,
                    },
                )
            })
            .unwrap();
        (db, id)
    }

    #[test]
    fn enqueue_is_idempotent_per_kind_and_video() {
        let (db, v) = setup();
        db.call_blocking(|c| {
            let a = enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
            let b = enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
            let other = enqueue(c, &NewJob::new(JobKind::Probe, Some(v)))?;
            assert_eq!(a, b);
            assert_ne!(a, other);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn claim_complete_and_priority() {
        let (db, v) = setup();
        db.call_blocking(|c| {
            // A little ahead of the enqueue time, which is taken from the wall clock.
            let now = Utc::now() + Duration::seconds(1);
            let low = enqueue(c, &NewJob::new(JobKind::Sort, None))?;
            let high = enqueue(c, &NewJob::new(JobKind::Sort, Some(v)).priority(10))?;
            let first = claim(c, JobKind::Sort, "w1", Duration::seconds(30), now)?.unwrap();
            assert_eq!(first.id, high);
            assert_eq!(first.attempts, 1);
            assert_eq!(first.state, JobState::Running);
            let second = claim(c, JobKind::Sort, "w1", Duration::seconds(30), now)?.unwrap();
            assert_eq!(second.id, low);
            assert!(claim(c, JobKind::Sort, "w1", Duration::seconds(30), now)?.is_none());

            assert!(matches!(complete(c, high, "w2"), Err(DbError::Conflict(_))));
            complete(c, high, "w1")?;
            assert_eq!(get(c, high)?.state, JobState::Done);
            // A finished job no longer blocks a new one for the same video.
            let again = enqueue(c, &NewJob::new(JobKind::Sort, Some(v)))?;
            assert_ne!(again, high);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn fail_retries_then_gives_up() {
        let (db, v) = setup();
        db.call_blocking(|c| {
            // A little ahead of the enqueue time, which is taken from the wall clock.
            let now = Utc::now() + Duration::seconds(1);
            let id = enqueue(c, &NewJob::new(JobKind::Probe, Some(v)).max_attempts(2))?;
            claim(c, JobKind::Probe, "w", Duration::seconds(30), now)?.unwrap();
            let out = fail(c, id, "w", "boom", true, Duration::seconds(60), now)?;
            assert_eq!(out, FailOutcome::Retrying);
            // Backoff: not ready yet.
            assert!(claim(c, JobKind::Probe, "w", Duration::seconds(30), now)?.is_none());
            let later = now + Duration::seconds(61);
            claim(c, JobKind::Probe, "w", Duration::seconds(30), later)?.unwrap();
            let out = fail(c, id, "w", "boom again", true, Duration::seconds(60), later)?;
            assert_eq!(out, FailOutcome::Failed);
            let job = get(c, id)?;
            assert_eq!(job.state, JobState::Failed);
            assert_eq!(job.last_error.as_deref(), Some("boom again"));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn non_retryable_fails_immediately() {
        let (db, v) = setup();
        db.call_blocking(|c| {
            // A little ahead of the enqueue time, which is taken from the wall clock.
            let now = Utc::now() + Duration::seconds(1);
            let id = enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
            claim(c, JobKind::Hash, "w", Duration::seconds(30), now)?;
            assert_eq!(
                fail(c, id, "w", "bad file", false, Duration::zero(), now)?,
                FailOutcome::Failed
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn expired_leases_are_requeued() {
        let (db, v) = setup();
        db.call_blocking(|c| {
            // A little ahead of the enqueue time, which is taken from the wall clock.
            let now = Utc::now() + Duration::seconds(1);
            let id = enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
            claim(c, JobKind::Hash, "w", Duration::seconds(30), now)?;
            assert!(requeue_expired(c, now + Duration::seconds(10))?.is_empty());
            extend_lease(
                c,
                id,
                "w",
                Duration::seconds(60),
                now + Duration::seconds(20),
            )?;
            assert!(requeue_expired(c, now + Duration::seconds(40))?.is_empty());
            assert_eq!(requeue_expired(c, now + Duration::seconds(90))?, vec![id]);
            let job = get(c, id)?;
            assert_eq!(job.state, JobState::Queued);
            assert_eq!(job.lease_owner, None);
            // The old owner can no longer complete it.
            assert!(complete(c, id, "w").is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn release_does_not_count_the_attempt() {
        let (db, v) = setup();
        db.call_blocking(|c| {
            // A little ahead of the enqueue time, which is taken from the wall clock.
            let now = Utc::now() + Duration::seconds(1);
            let id = enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
            claim_job(c, id, "w", Duration::seconds(30), now)?;
            assert!(matches!(
                claim_job(c, id, "x", Duration::seconds(30), now),
                Err(DbError::Conflict(_))
            ));
            release(c, id, "w")?;
            let job = get(c, id)?;
            assert_eq!((job.state, job.attempts), (JobState::Queued, 0));
            claim_job(c, id, "x", Duration::seconds(30), now)?;
            assert_eq!(release_owner(c, "x")?, vec![id]);
            assert_eq!(cancel_for_video(c, v)?, 1);
            assert_eq!(get(c, id)?.state, JobState::Cancelled);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn counts_by_kind_and_state() {
        let (db, v) = setup();
        db.call_blocking(|c| {
            enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
            enqueue(c, &NewJob::new(JobKind::Probe, Some(v)))?;
            claim(
                c,
                JobKind::Probe,
                "w",
                Duration::seconds(5),
                Utc::now() + Duration::seconds(1),
            )?;
            let counts = counts(c)?;
            assert!(counts.contains(&(JobKind::Hash, JobState::Queued, 1)));
            assert!(counts.contains(&(JobKind::Probe, JobState::Running, 1)));
            assert_eq!(running(c, Some(JobKind::Probe))?.len(), 1);
            Ok(())
        })
        .unwrap();
    }
}
