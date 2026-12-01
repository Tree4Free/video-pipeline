//! Local job leases and startup reconcile (issue #267).
//!
//! While a job runs, the encoder keeps `<workdir_root>/.leases/<video_id>.json`. The file lives
//! outside the job workdir because `prepare_workdir` wipes that directory. It is removed when the
//! handler returns (also on panic). If the process dies, the lease stays; on the next start
//! [`reconcile`] removes the stale workdir and, if NATS will not redeliver the job any more
//! (`attempt >= max_deliver`), reports `encode.failed` (`will_retry: false`) + `video.rejected`
//! so the video does not stay in `ENCODING`.
//!
//! The stored `max_deliver` may be stale if `max_retries` changed between runs; reconcile uses
//! the stored value. Only `workdir_root` is touched, never `/data`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vp_common::generated::EncodeRequestedV1;

use crate::job::JobEmitter;
use crate::service::give_up;

const LEASE_DIR: &str = ".leases";

/// State of one running job (local file, not a NATS message).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct JobLease {
    pub request: EncodeRequestedV1,
    pub attempt: u64,
    pub max_deliver: i64,
    pub instance: String,
    pub started_at: String,
}

impl JobLease {
    fn last_attempt(&self) -> bool {
        self.max_deliver > 0 && self.attempt >= self.max_deliver as u64
    }
}

fn lease_path(root: &Path, video_id: &str) -> PathBuf {
    root.join(LEASE_DIR).join(format!("{video_id}.json"))
}

/// Removes the lease file on drop.
#[derive(Debug)]
pub(crate) struct LeaseGuard {
    path: Option<PathBuf>,
}

impl LeaseGuard {
    /// Writes the lease atomically. A failure is logged and does not stop the job.
    pub(crate) fn write(root: &Path, lease: &JobLease) -> Self {
        let video_id = lease.request.video_id.to_string();
        let path = lease_path(root, &video_id);
        let res = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(root.join(LEASE_DIR))?;
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(lease)?)?;
            std::fs::rename(&tmp, &path)
        })();
        match res {
            Ok(()) => Self { path: Some(path) },
            Err(e) => {
                tracing::warn!(%video_id, error = %e, "Could not write job lease");
                Self { path: None }
            }
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.path {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Outcome counts of one [`reconcile`] run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ReconcileReport {
    /// Last delivery was interrupted: terminal events sent.
    pub rejected: usize,
    /// Deliveries remain: NATS redelivers, nothing emitted.
    pub redelivered: usize,
    /// Lease of another instance, left alone.
    pub foreign: usize,
    /// Unreadable lease file or failed emit; kept for the next start.
    pub kept: usize,
}

/// Handles the leases `instance` left behind. Run before consumers start.
pub(crate) async fn reconcile<E, F>(root: &Path, instance: &str, emitter_for: F) -> ReconcileReport
where
    E: JobEmitter,
    F: Fn(&EncodeRequestedV1) -> E,
{
    let mut report = ReconcileReport::default();
    let Ok(dir) = std::fs::read_dir(root.join(LEASE_DIR)) else {
        return report;
    };
    let mut files: Vec<PathBuf> = dir
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    for path in files {
        let lease: JobLease = match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
        {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(file = %path.display(), error = %e, "Unreadable job lease, skipped");
                report.kept += 1;
                continue;
            }
        };
        let video_id = lease.request.video_id.to_string();
        if lease.instance != instance {
            tracing::warn!(%video_id, lease_instance = %lease.instance, "Job lease of another instance, skipped");
            report.foreign += 1;
            continue;
        }
        let _ = std::fs::remove_dir_all(root.join(&video_id));
        if lease.last_attempt() {
            let detail = format!(
                "encoder restarted during the last delivery attempt ({})",
                lease.started_at
            );
            let emitter = emitter_for(&lease.request);
            if let Err(e) = give_up(
                &emitter,
                &lease.request,
                lease.attempt,
                "interrupted",
                &detail,
            )
            .await
            {
                tracing::error!(%video_id, error = %e, "Could not report interrupted job, lease kept");
                report.kept += 1;
                continue;
            }
            report.rejected += 1;
        } else {
            tracing::info!(%video_id, attempt = lease.attempt, "Interrupted job will be redelivered by NATS");
            report.redelivered += 1;
        }
        let _ = std::fs::remove_file(&path);
    }
    tracing::info!(
        rejected = report.rejected,
        redelivered = report.redelivered,
        foreign = report.foreign,
        kept = report.kept,
        "Job lease reconcile done"
    );
    report
}

#[cfg(test)]
mod tests;
