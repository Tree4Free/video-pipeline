//! Retention of the `logs` table: by age (`retention_days`) and row count (`max_rows`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use vp_common::generated::LogsConfig;

use super::SharedLogsSettings;
use crate::db::Writer;
use crate::db::logs::prune;
use crate::live::Clock;

/// Rows deleted per transaction.
pub const CHUNK: usize = 5_000;

/// Timing of the retention task (defaults are the production values).
#[derive(Debug, Clone, Copy)]
pub struct RetentionTiming {
    /// First run after the start.
    pub first: Duration,
    /// Regular distance between runs.
    pub every: Duration,
    /// How often the burst guard looks at the insert counter.
    pub poll: Duration,
}

impl Default for RetentionTiming {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(30),
            every: Duration::from_secs(600),
            poll: Duration::from_secs(5),
        }
    }
}

/// Deletes everything the settings no longer allow, in chunks of [`CHUNK`] rows (one short
/// transaction each). Returns the number of deleted rows.
pub async fn prune_now(
    writer: &Writer,
    cfg: &LogsConfig,
    now: SystemTime,
) -> Result<u64, crate::db::DbError> {
    let days = i64::try_from(cfg.retention_days.get()).unwrap_or(i64::MAX / 86_400 / 2);
    let cutoff = DateTime::<Utc>::from(now)
        .checked_sub_signed(chrono::Duration::days(days))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let max_rows = u64::try_from(cfg.max_rows).unwrap_or(0);
    let mut total = 0;
    loop {
        let cutoff = cutoff.clone();
        let n = writer
            .call(move |conn| prune(conn, &cutoff, max_rows, CHUNK))
            .await?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
    }
}

/// Starts the retention task: first run after `timing.first`, then every `timing.every` and
/// additionally when more than `max_rows / 10` records were stored since the last run (burst
/// guard). A failed run is retried after `timing.first`. Logs one `debug!` per run that deleted
/// something, never per stored batch.
pub fn spawn_retention(
    writer: Writer,
    settings: SharedLogsSettings,
    inserted: Arc<AtomicU64>,
    clock: Clock,
    timing: RetentionTiming,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut next = tokio::time::Instant::now() + timing.first;
        let mut seen = inserted.load(Ordering::Relaxed);
        let mut poll = tokio::time::interval(timing.poll);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = poll.tick() => {}
            }
            let cfg = settings.get();
            let stored = inserted.load(Ordering::Relaxed);
            let burst = stored.saturating_sub(seen) > u64::try_from(cfg.max_rows).unwrap_or(0) / 10;
            if tokio::time::Instant::now() < next && !burst {
                continue;
            }
            seen = stored;
            next = tokio::time::Instant::now() + timing.every;
            match prune_now(&writer, &cfg, clock()).await {
                Ok(0) => {}
                Ok(n) => tracing::debug!(deleted = n, "pruned log records"),
                Err(e) => {
                    // Retry soon instead of after `every`: a transient error (e.g. a locked
                    // table) must not suspend pruning for a whole interval.
                    next = tokio::time::Instant::now() + timing.first;
                    tracing::warn!(error = %e, "log retention failed");
                }
            }
        }
    })
}
