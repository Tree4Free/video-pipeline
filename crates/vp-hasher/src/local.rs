//! The built-in worker: hashes inside the server, dispatched like any remote worker
//! (worker id [`LOCAL_WORKER_ID`]).

use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use vp_catalog::hash_workers::{self, LOCAL_WORKER_ID};
use vp_catalog::jobs::{self, Job};
use vp_catalog::videos;
use vp_core::events::EventKind;
use vp_hash_api::hashing::{self, HashProgress};

use crate::dispatcher::{LeaseError, LeaseParams};
use crate::{Hasher, results};

/// Default concurrency of the local worker when it is first created.
pub const DEFAULT_CONCURRENCY: i64 = 1;

/// Runs the local worker until `shutdown` is cancelled. Leases are released on shutdown.
pub async fn run(hasher: Hasher, shutdown: CancellationToken) {
    if let Err(e) = hasher
        .db
        .call(|c| hash_workers::ensure_local(c, DEFAULT_CONCURRENCY))
        .await
    {
        tracing::error!(error = %e, "cannot register the local hash worker");
        return;
    }
    let mut tasks: JoinSet<()> = JoinSet::new();
    loop {
        while tasks.try_join_next().is_some() {}
        let limit = match hasher
            .db
            .call(|c| hash_workers::get(c, LOCAL_WORKER_ID))
            .await
        {
            Ok(w) => w.max_concurrent.max(1) as usize,
            Err(e) => {
                tracing::error!(error = %e, "reading local worker settings failed");
                1
            }
        };
        let free = limit.saturating_sub(tasks.len());
        if free == 0 {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = tasks.join_next() => continue,
            }
        }
        let settings = match hasher.settings().await {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "reading hash settings failed");
                if sleep_or_stop(&shutdown, Duration::from_secs(5)).await {
                    break;
                }
                continue;
            }
        };
        let params = LeaseParams {
            max_jobs: free,
            wait: Duration::from_secs(5),
            lease: chrono::Duration::seconds(i64::from(settings.lease_seconds)),
            yield_after: chrono::Duration::seconds(i64::from(settings.yield_seconds)),
            settings_rev: None,
        };
        let leased = tokio::select! {
            () = shutdown.cancelled() => break,
            r = hasher.dispatcher.lease(LOCAL_WORKER_ID, params) => r,
        };
        match leased {
            Ok(jobs) => {
                for job in jobs {
                    tasks.spawn(hash_job(hasher.clone(), job, shutdown.clone()));
                }
            }
            Err(LeaseError::Disabled(_)) => {
                if sleep_or_stop(&shutdown, Duration::from_secs(5)).await {
                    break;
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "local worker lease failed");
                if sleep_or_stop(&shutdown, Duration::from_secs(5)).await {
                    break;
                }
            }
        }
    }
    tasks.shutdown().await;
    match hasher
        .db
        .call(|c| jobs::release_owner(c, LOCAL_WORKER_ID))
        .await
    {
        Ok(ids) if !ids.is_empty() => tracing::info!(jobs = ?ids, "released local hash jobs"),
        Ok(_) => {}
        Err(e) => tracing::error!(error = %e, "releasing local hash jobs failed"),
    }
}

/// Sleeps; returns `true` if shutdown was requested.
async fn sleep_or_stop(shutdown: &CancellationToken, d: Duration) -> bool {
    tokio::select! {
        () = shutdown.cancelled() => true,
        () = tokio::time::sleep(d) => false,
    }
}

/// Hashes one leased job, with heartbeats, and reports the outcome.
async fn hash_job(hasher: Hasher, job: Job, shutdown: CancellationToken) {
    let job_id = job.id;
    let Some(video_id) = job.video_id else {
        let _ =
            results::record_failure(&hasher, job_id, LOCAL_WORKER_ID, false, "job has no video")
                .await;
        return;
    };
    let settings = match hasher.settings().await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "reading hash settings failed");
            return;
        }
    };
    let video = match hasher.db.call(move |c| videos::get(c, video_id)).await {
        Ok(v) => v,
        Err(e) => {
            let _ = results::record_failure(&hasher, job_id, LOCAL_WORKER_ID, true, &e.to_string())
                .await;
            return;
        }
    };
    let Some(path) = video.path else {
        let _ = results::record_failure(
            &hasher,
            job_id,
            LOCAL_WORKER_ID,
            false,
            "video has no file path",
        )
        .await;
        return;
    };
    let physical = hasher.storage.to_physical(&path);
    hasher.bus.publish(
        Some(video_id),
        EventKind::HashStarted {
            worker: LOCAL_WORKER_ID.into(),
        },
    );

    let (tx, mut rx) = mpsc::unbounded_channel::<HashProgress>();
    let profile = settings.profile.clone();
    let tools = hasher.tools.clone();
    let started = std::time::Instant::now();
    let mut work = tokio::task::spawn_blocking(move || {
        hashing::hash_file(&profile, &tools, &physical, |p| {
            let _ = tx.send(p);
        })
    });

    let heartbeat = Duration::from_secs(u64::from(settings.heartbeat_seconds.max(1)));
    let lease = chrono::Duration::seconds(i64::from(settings.lease_seconds));
    let mut ticker = tokio::time::interval(heartbeat);
    ticker.tick().await;
    let mut last = None;
    let outcome = loop {
        tokio::select! {
            r = &mut work => break r,
            Some(p) = rx.recv() => last = Some(p),
            _ = ticker.tick() => {
                let r = hasher.db.call(move |c| {
                    jobs::extend_lease(c, job_id, LOCAL_WORKER_ID, lease, chrono::Utc::now())
                }).await;
                if let Err(e) = r {
                    tracing::warn!(job = %job_id, error = %e, "lease lost while hashing");
                }
                if let Some(p) = last {
                    hasher.bus.publish(Some(video_id), EventKind::HashProgress {
                        worker: LOCAL_WORKER_ID.into(),
                        percent: p.percent.unwrap_or(0.0),
                    });
                }
            }
            () = shutdown.cancelled() => {
                // The blocking hash keeps running until ffmpeg ends; its result is dropped
                // and the lease is released by the caller.
                return;
            }
        }
    };

    let result = match outcome {
        Ok(Ok(frames)) => results::store_result(
            &hasher,
            job_id,
            LOCAL_WORKER_ID,
            &settings.profile.id(),
            &frames,
            Some(started.elapsed().as_secs_f64()),
        )
        .await
        .map(|_| ()),
        Ok(Err(e)) => results::record_failure(
            &hasher,
            job_id,
            LOCAL_WORKER_ID,
            e.is_retryable(),
            &e.to_string(),
        )
        .await
        .map(|_| ()),
        Err(join) => {
            results::record_failure(&hasher, job_id, LOCAL_WORKER_ID, true, &join.to_string())
                .await
                .map(|_| ())
        }
    };
    if let Err(e) = result {
        tracing::warn!(job = %job_id, error = %e, "reporting the hash result failed");
    }
}
