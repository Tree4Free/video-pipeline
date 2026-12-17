//! Intake of hash results and failures, shared by the local worker and the remote API.

use chrono::Utc;
use vp_catalog::frames::{self, Frame};
use vp_catalog::hash_runs::{self, NewRun};
use vp_catalog::hash_workers;
use vp_catalog::jobs::{self, FailOutcome, JobKind, JobState, NewJob};
use vp_catalog::{DbError, videos};
use vp_core::JobId;
use vp_core::events::EventKind;
use vp_hash_api::{FrameHash, ResultResponse};

use crate::Hasher;

/// Errors of [`store_result`] and [`record_failure`].
#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    /// The job is not (or no longer) leased by this worker.
    #[error("job {0} is not leased by this worker")]
    LeaseLost(JobId),
    #[error("invalid result: {0}")]
    Invalid(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Parses and validates frames.
pub fn parse_frames(frames: &[FrameHash]) -> Result<Vec<Frame>, String> {
    if frames.is_empty() {
        return Err("no frames".into());
    }
    let mut out = Vec::with_capacity(frames.len());
    let mut last_ts = f64::NEG_INFINITY;
    let mut last_number = None;
    for (i, f) in frames.iter().enumerate() {
        if f.quality > 100 {
            return Err(format!("frame {i}: quality {} is above 100", f.quality));
        }
        if !f.timestamp_s.is_finite() || f.timestamp_s < 0.0 || f.timestamp_s < last_ts {
            return Err(format!(
                "frame {i}: timestamps must be ascending and non-negative"
            ));
        }
        if last_number.is_some_and(|n| f.frame_number <= n) {
            return Err(format!(
                "frame {i}: frame numbers must be strictly ascending"
            ));
        }
        let bytes =
            hex::decode(f.hash.trim()).map_err(|_| format!("frame {i}: hash is not hex"))?;
        let hash: [u8; 32] = bytes
            .try_into()
            .map_err(|_| format!("frame {i}: hash is not 256 bits"))?;
        let frame_number = i64::try_from(f.frame_number)
            .map_err(|_| format!("frame {i}: frame number too large"))?;
        last_ts = f.timestamp_s;
        last_number = Some(f.frame_number);
        out.push(Frame {
            frame_number,
            timestamp_s: f.timestamp_s,
            quality: f.quality,
            hash,
        });
    }
    Ok(out)
}

fn hamming(a: &[u8; 32], b: &[u8; 32]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Drops frames whose hash differs from the last kept frame by less than `distance`.
/// The first frame is always kept. `0` keeps everything.
pub fn thin(frames: Vec<Frame>, distance: u32) -> Vec<Frame> {
    if distance == 0 {
        return frames;
    }
    let mut kept: Vec<Frame> = Vec::with_capacity(frames.len());
    for f in frames {
        match kept.last() {
            Some(last) if hamming(&last.hash, &f.hash) < distance => {}
            _ => kept.push(f),
        }
    }
    kept
}

/// Records a finished job for the worker statistics. Only logs on errors: statistics must
/// not fail a result.
fn record_run(
    c: &rusqlite::Connection,
    hasher_granted: Option<i64>,
    worker: &str,
    video_id: Option<i64>,
    ok: bool,
    elapsed_s: Option<f64>,
) {
    let result = hash_workers::find(c, worker).and_then(|w| {
        let limit = w.map_or(1, |w| w.max_concurrent);
        let parallel = hasher_granted.map_or(limit, |g| g.min(limit));
        hash_runs::record(
            c,
            &NewRun {
                worker_id: worker,
                video_id,
                ok,
                elapsed_s,
                parallel,
            },
            Utc::now(),
        )
    });
    if let Err(e) = result {
        tracing::warn!(worker, error = %e, "recording the hash run failed");
    }
}

/// Stores the frames of a completed hash job, completes it and queues the match job.
/// `elapsed_s` is the time the worker spent on it, for the statistics.
///
/// A result for a job that is already done is accepted and ignored (`accepted: false`),
/// so a worker whose lease expired while another one finished does not see an error.
pub async fn store_result(
    hasher: &Hasher,
    job_id: JobId,
    worker: &str,
    profile_id: &str,
    frames: &[FrameHash],
    elapsed_s: Option<f64>,
) -> Result<ResultResponse, IntakeError> {
    let settings = hasher.settings().await?;
    let job = hasher.db.call(move |c| jobs::get(c, job_id)).await?;
    if job.kind != JobKind::Hash {
        return Err(IntakeError::Invalid(format!(
            "job {job_id} is not a hash job"
        )));
    }
    if job.state == JobState::Done {
        return Ok(ResultResponse {
            accepted: false,
            frames_stored: 0,
        });
    }
    if job.state != JobState::Running || job.lease_owner.as_deref() != Some(worker) {
        return Err(IntakeError::LeaseLost(job_id));
    }
    let active = settings.profile.id();
    if profile_id != active {
        return Err(IntakeError::Invalid(format!(
            "profile {profile_id} is not the active profile {active}"
        )));
    }
    let video_id = job
        .video_id
        .ok_or_else(|| IntakeError::Invalid(format!("job {job_id} has no video")))?;
    let parsed = parse_frames(frames).map_err(IntakeError::Invalid)?;
    let kept = thin(parsed, settings.frame_dedupe_distance);
    let count = kept.len();
    let owner = worker.to_owned();
    let profile = active.clone();
    let granted = hasher.dispatcher.granted(worker);
    hasher
        .db
        .call(move |c| {
            // Check the lease again right before writing.
            let job = jobs::get(c, job_id)?;
            if job.state != JobState::Running || job.lease_owner.as_deref() != Some(&owner) {
                return Err(DbError::Conflict("lease lost".into()));
            }
            frames::store(c, video_id, &profile, &kept)?;
            jobs::complete(c, job_id, &owner)?;
            jobs::enqueue(c, &NewJob::new(JobKind::Match, Some(video_id)))?;
            record_run(c, granted, &owner, Some(video_id.0), true, elapsed_s);
            Ok(())
        })
        .await
        .map_err(|e| match e {
            DbError::Conflict(_) => IntakeError::LeaseLost(job_id),
            e => IntakeError::Db(e),
        })?;
    hasher.bus.publish(
        Some(video_id),
        EventKind::VideoHashed {
            worker: worker.to_owned(),
            frames: count as u32,
            profile: active,
        },
    );
    hasher.dispatcher.wake();
    Ok(ResultResponse {
        accepted: true,
        frames_stored: count as u64,
    })
}

/// Records a failed hash job. When it will not be retried, the pipeline is told through
/// [`crate::HashHooks::hash_failed`].
pub async fn record_failure(
    hasher: &Hasher,
    job_id: JobId,
    worker: &str,
    retryable: bool,
    message: &str,
) -> Result<FailOutcome, IntakeError> {
    let settings = hasher.settings().await?;
    let owner = worker.to_owned();
    let msg = message.to_owned();
    let backoff = chrono::Duration::seconds(i64::from(settings.retry_backoff_seconds));
    let granted = hasher.dispatcher.granted(worker);
    let (outcome, video_id) = hasher
        .db
        .call(move |c| {
            let job = jobs::get(c, job_id)?;
            let outcome = jobs::fail(c, job_id, &owner, &msg, retryable, backoff, Utc::now())?;
            record_run(c, granted, &owner, job.video_id.map(|v| v.0), false, None);
            Ok((outcome, job.video_id))
        })
        .await
        .map_err(|e| match e {
            DbError::Conflict(_) => IntakeError::LeaseLost(job_id),
            e => IntakeError::Db(e),
        })?;
    tracing::warn!(job = %job_id, worker, retryable, ?outcome, message, "hash job failed");
    if outcome == FailOutcome::Failed
        && let Some(video_id) = video_id
    {
        hasher.hooks.hash_failed(video_id, message.to_owned()).await;
    }
    hasher.dispatcher.wake();
    Ok(outcome)
}

/// Queues a hash job for a video (idempotent) and wakes the dispatcher.
pub async fn queue_hash(hasher: &Hasher, video_id: vp_core::VideoId) -> Result<JobId, DbError> {
    let settings = hasher.settings().await?;
    let id = hasher
        .db
        .call(move |c| {
            // Probe must have run; the video must exist.
            videos::get(c, video_id)?;
            jobs::enqueue(
                c,
                &NewJob::new(JobKind::Hash, Some(video_id))
                    .max_attempts(i64::from(settings.max_attempts)),
            )
        })
        .await?;
    hasher.bus.publish(Some(video_id), EventKind::HashQueued);
    hasher.dispatcher.wake();
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fh(n: u64, ts: f64, byte: u8) -> FrameHash {
        FrameHash {
            frame_number: n,
            timestamp_s: ts,
            quality: 80,
            hash: hex::encode([byte; 32]),
        }
    }

    #[test]
    fn parse_validates() {
        assert!(parse_frames(&[]).is_err());
        assert!(parse_frames(&[fh(0, 0.0, 1), fh(1, 0.5, 2)]).is_ok());
        assert!(parse_frames(&[fh(1, 0.0, 1), fh(1, 0.5, 2)]).is_err());
        assert!(parse_frames(&[fh(0, 1.0, 1), fh(1, 0.5, 2)]).is_err());
        let mut bad = fh(0, 0.0, 1);
        bad.hash = "zz".into();
        assert!(parse_frames(&[bad]).is_err());
        let mut short = fh(0, 0.0, 1);
        short.hash = "abcd".into();
        assert!(parse_frames(&[short]).is_err());
        let mut q = fh(0, 0.0, 1);
        q.quality = 101;
        assert!(parse_frames(&[q]).is_err());
    }

    #[test]
    fn thinning_keeps_changes() {
        let frames = parse_frames(&[
            fh(0, 0.0, 0b0000_0000),
            fh(1, 0.5, 0b0000_0000),
            fh(2, 1.0, 0b0000_0001), // 32 bits differ
            fh(3, 1.5, 0b0000_0001),
        ])
        .unwrap();
        assert_eq!(thin(frames.clone(), 0).len(), 4);
        let kept = thin(frames, 10);
        assert_eq!(
            kept.iter().map(|f| f.frame_number).collect::<Vec<_>>(),
            [0, 2]
        );
    }
}
