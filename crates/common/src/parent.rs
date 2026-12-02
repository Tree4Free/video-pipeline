//! Optional parent-process watch (`VP_EXIT_WITH_PARENT`, #277).
//!
//! The Mac app starts services as child processes. If the app crashes or is killed with
//! `kill -9`, the children get no SIGTERM. With the watch enabled, the process records its
//! parent PID at startup and polls it; POSIX reparents orphans (to `launchd`/`init`, PID 1, or a
//! subreaper), so a changed PID means the parent is gone and the graceful shutdown starts.
//!
//! The parent must spawn the service directly (or via `exec`), not through a lingering shell.

use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Interval between parent PID checks.
pub const PARENT_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Starts the parent watch; cancels `shutdown` as soon as the parent process is gone.
///
/// The initial parent PID is read synchronously, before the task is spawned. On non-unix
/// platforms a warning is logged and the returned task ends immediately.
pub fn spawn_parent_watch(shutdown: CancellationToken, interval: Duration) -> JoinHandle<()> {
    #[cfg(unix)]
    {
        let ppid = std::os::unix::process::parent_id;
        let initial = ppid();
        let stop = shutdown.clone();
        tokio::spawn(watch_parent(
            initial,
            ppid,
            interval,
            shutdown,
            // Also arms the hard shutdown deadline (#299).
            move || crate::runtime::request_stop(&stop),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = (shutdown, interval);
        tracing::warn!("VP_EXIT_WITH_PARENT is not supported on this platform, ignoring");
        tokio::spawn(async {})
    }
}

/// Testable core: `ppid` is the PID source. Returns when `shutdown` is cancelled (by anyone) or
/// when the parent PID differs from `initial` (then calls `on_lost`, which must cancel
/// `shutdown`).
pub(crate) async fn watch_parent(
    initial: u32,
    mut ppid: impl FnMut() -> u32,
    interval: Duration,
    shutdown: CancellationToken,
    on_lost: impl FnOnce(),
) {
    if initial == 1 {
        tracing::warn!(
            initial_ppid = initial,
            "parent process exited, shutting down"
        );
        on_lost();
        return;
    }
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(interval) => {
                let current = ppid();
                if current != initial {
                    tracing::warn!(
                        initial_ppid = initial,
                        current_ppid = current,
                        "parent process exited, shutting down"
                    );
                    on_lost();
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const TICK: Duration = Duration::from_millis(100);

    #[tokio::test(start_paused = true)]
    async fn parent_change_cancels_shutdown() {
        let pid = Arc::new(AtomicU32::new(4242));
        let shutdown = CancellationToken::new();
        let src = pid.clone();
        let task = tokio::spawn(watch_parent(
            4242,
            move || src.load(Ordering::SeqCst),
            TICK,
            shutdown.clone(),
            {
                let s = shutdown.clone();
                move || s.cancel()
            },
        ));
        tokio::time::sleep(TICK * 3).await;
        assert!(!shutdown.is_cancelled());
        pid.store(1, Ordering::SeqCst);
        tokio::time::timeout(TICK * 3, shutdown.cancelled())
            .await
            .expect("shutdown after parent change");
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn unchanged_parent_keeps_running_until_external_shutdown() {
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(watch_parent(4242, || 4242, TICK, shutdown.clone(), || {}));
        tokio::time::sleep(TICK * 20).await;
        assert!(!shutdown.is_cancelled());
        assert!(!task.is_finished());
        shutdown.cancel();
        tokio::time::timeout(TICK * 3, task)
            .await
            .expect("task ends after external shutdown")
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn initial_ppid_one_shuts_down_immediately() {
        let shutdown = CancellationToken::new();
        let s = shutdown.clone();
        watch_parent(1, || 1, TICK, shutdown.clone(), move || s.cancel()).await;
        assert!(shutdown.is_cancelled());
    }
}
