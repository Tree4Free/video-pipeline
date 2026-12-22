//! Background tasks that are not owned by a module.

use std::time::Duration;

use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use vp_catalog::jobs;

use crate::app::App;

/// How often expired job leases are put back into the queue.
const LEASE_REAPER_INTERVAL: Duration = Duration::from_secs(15);

/// Starts all background tasks; they stop when `shutdown` is cancelled.
pub fn spawn_all(app: &App, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
    let mut tasks = app.analyzer.spawn(shutdown.clone());
    tasks.push(tokio::spawn(app.sorter.clone().run(shutdown.clone())));
    tasks.extend([
        tokio::spawn(persist_events(app.clone(), shutdown.clone())),
        tokio::spawn(reap_leases(app.clone(), shutdown.clone())),
        tokio::spawn(sweep_sessions(app.clone(), shutdown.clone())),
        tokio::spawn(vp_hasher::local::run(app.hasher.clone(), shutdown.clone())),
        tokio::spawn(app.extensions.clone().run(shutdown.clone())),
        tokio::spawn(run_matcher(app.clone(), shutdown)),
    ]);
    tasks
}

/// Builds the duplicate index for the active hash profile and runs match jobs.
async fn run_matcher(app: App, shutdown: CancellationToken) {
    let profile = loop {
        match app.hasher.settings().await {
            Ok(s) => break s.profile.id(),
            Err(e) => {
                tracing::warn!(error = %e, "loading the hash settings failed; retrying");
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
                }
            }
        }
    };
    app.matcher.clone().run(profile, shutdown).await;
}

/// Stores every non-transient event of the bus in the event log and queues the extension hooks
/// that listen to it.
async fn persist_events(app: App, shutdown: CancellationToken) {
    let mut rx = app.bus.subscribe();
    loop {
        let event = tokio::select! {
            () = shutdown.cancelled() => return,
            r = rx.recv() => match r {
                Ok(e) => e,
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "event log fell behind, events lost");
                    continue;
                }
                Err(RecvError::Closed) => return,
            },
        };
        if event.kind.is_transient() {
            continue;
        }
        let extensions = app.extensions.clone();
        let stored = app
            .db
            .call(move |c| extensions.store_event(c, &event))
            .await;
        if let Err(e) = stored {
            tracing::error!(error = %e, "storing event failed");
        }
    }
}

/// Ends hash worker sessions that have been silent for three lease periods.
async fn sweep_sessions(app: App, shutdown: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = tick.tick() => {}
        }
        let lease = match app.hasher.settings().await {
            Ok(s) => s.lease_seconds,
            Err(e) => {
                tracing::error!(error = %e, "reading hash settings failed");
                continue;
            }
        };
        app.worker_api
            .sweep(Duration::from_secs(u64::from(lease) * 3))
            .await;
    }
}

/// Puts jobs whose lease expired back into the queue.
async fn reap_leases(app: App, shutdown: CancellationToken) {
    let mut tick = tokio::time::interval(LEASE_REAPER_INTERVAL);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = tick.tick() => {}
        }
        match app
            .db
            .call(|c| jobs::requeue_expired(c, chrono::Utc::now()))
            .await
        {
            Ok(ids) if !ids.is_empty() => {
                tracing::warn!(jobs = ?ids, "requeued jobs with expired leases");
                app.hasher.dispatcher.wake();
            }
            Ok(_) => {}
            Err(e) => tracing::error!(error = %e, "requeueing expired jobs failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vp_catalog::events;
    use vp_core::VideoId;
    use vp_core::events::EventKind;

    #[tokio::test]
    async fn events_from_the_bus_are_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::app::tests::test_app(dir.path());
        let shutdown = CancellationToken::new();
        let handle = tokio::spawn(persist_events(app.clone(), shutdown.clone()));
        tokio::task::yield_now().await;
        // Subscribing happens inside the task; retry publishing until it is stored.
        let mut stored = Vec::new();
        for _ in 0..50 {
            app.bus.publish(Some(VideoId(3)), EventKind::VideoUnique);
            tokio::time::sleep(Duration::from_millis(20)).await;
            stored = app
                .db
                .call(|c| events::for_video(c, VideoId(3)))
                .await
                .unwrap();
            if !stored.is_empty() {
                break;
            }
        }
        assert!(!stored.is_empty());
        shutdown.cancel();
        handle.await.unwrap();
    }
}
