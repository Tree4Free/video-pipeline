//! Orphaned-encode watchdog (Design-Doc 10, "Hängende Jobs").
//!
//! A video can sit in `encode_status` `ENCODING` although no encoder works on it any more
//! (encoder crash between `encode.started` and the terminal event, lost lease, killed host).
//! Nothing in the event stream ever resolves that, so the catalog looks for such videos itself
//! and asks the analyzer to queue the encode again with `job.retry { stage: encode, orphaned: true }`.
//!
//! Only `ENCODING` is watched: `QUEUED` legitimately lasts long (full queues, paused or
//! switched-off encoders). The analyzer owns the retry budget and gives up with
//! `vp.encode.failed` (`will_retry: false`, `encode_status` `FAILED`), so this module never
//! decides how often a video is retried.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;
use vp_common::WATCHDOG_REQUESTER;
use vp_common::generated::{JobRetryV1, JobRetryV1Reason, JobStage, Ulid, UserName, VideoId};
use vp_common::nats::EventContext;

use crate::api::AppState;
use crate::api::commands::send;
use crate::api::error::ApiError;
use crate::db::stalled;
use crate::live::Clock;

/// Whether a video with `encode_status` `ENCODING` has lost its encoder.
///
/// All four conditions must hold:
/// - its last event is older than `liveness`,
/// - no progress message arrived within `liveness`,
/// - the catalog has been up for at least `liveness` (live progress is held in memory only,
///   so right after a restart "no progress seen" proves nothing).
pub fn is_orphaned(
    now: SystemTime,
    last_event_at: DateTime<Utc>,
    live_last_seen: Option<SystemTime>,
    uptime: Duration,
    liveness: Duration,
) -> bool {
    if uptime < liveness {
        return false;
    }
    let event_age = now
        .duration_since(SystemTime::from(last_event_at))
        .unwrap_or_default();
    if event_age <= liveness {
        return false;
    }
    match live_last_seen {
        Some(seen) => now.duration_since(seen).unwrap_or_default() > liveness,
        None => true,
    }
}

/// Outcome of one [`Watchdog::tick`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TickReport {
    /// Candidates: videos with `encode_status` `ENCODING` and without a recent event.
    pub checked: usize,
    /// `job.retry` commands sent.
    pub retried: usize,
    /// Skipped because an encoder still reports progress.
    pub skipped_live: usize,
    /// Skipped because the watchdog already sent a retry within the liveness window.
    pub skipped_recent: usize,
}

pub struct Watchdog {
    state: AppState,
    clock: Clock,
    started: SystemTime,
    /// `videos.id` → when the watchdog last sent a retry (suppresses re-sends until the
    /// projection has moved `encode_status` out of `ENCODING`).
    sent: Mutex<HashMap<i64, SystemTime>>,
}

impl Watchdog {
    /// `started` is the catalog start time on `clock`; uptime is `clock() - started`.
    pub fn new(state: AppState, clock: Clock, started: SystemTime) -> Self {
        Self {
            state,
            clock,
            started,
            sent: Mutex::default(),
        }
    }

    /// One pass: retries every orphaned video with `encode_status` `ENCODING` once per liveness window.
    pub async fn tick(&self) -> TickReport {
        let mut report = TickReport::default();
        let cfg = self.state.stuck_policy.get().watchdog.clone();
        if !cfg.enabled {
            return report;
        }
        let liveness_s = cfg.encoding_liveness_s.max(0) as u64;
        let liveness = Duration::from_secs(liveness_s);
        let now = (self.clock)();
        let uptime = now.duration_since(self.started).unwrap_or_default();
        if uptime < liveness {
            return report;
        }
        let now_utc = DateTime::<Utc>::from(now);
        let candidates = match self
            .state
            .readers
            .read(move |c| stalled::encoding_candidates(c, now_utc, liveness_s))
            .await
        {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "watchdog: cannot read candidates");
                return report;
            }
        };
        self.sent
            .lock()
            .expect("lock")
            .retain(|_, at| now.duration_since(*at).is_ok_and(|age| age <= liveness));
        report.checked = candidates.len();
        for c in candidates {
            let Ok(last_event) = DateTime::parse_from_rfc3339(&c.last_event_at) else {
                tracing::warn!(video = c.video.id, at = %c.last_event_at, "watchdog: bad event time");
                continue;
            };
            let last_event = last_event.with_timezone(&Utc);
            let seen = self.state.progress.last_seen(&c.video.correlation_id);
            if !is_orphaned(now, last_event, seen, uptime, liveness) {
                report.skipped_live += 1;
                continue;
            }
            if self.sent.lock().expect("lock").contains_key(&c.video.id) {
                report.skipped_recent += 1;
                continue;
            }
            let idle_s = now
                .duration_since(SystemTime::from(last_event))
                .unwrap_or_default()
                .as_secs();
            match self.retry(&c.video.correlation_id, idle_s).await {
                Ok(()) => {
                    self.sent.lock().expect("lock").insert(c.video.id, now);
                    report.retried += 1;
                    tracing::warn!(
                        video_id = %c.video.correlation_id,
                        idle_s,
                        "orphaned encode: job.retry sent"
                    );
                }
                Err(ApiError::CommandsUnavailable(_)) => {
                    tracing::warn!("watchdog: command bus unavailable, retrying next round");
                    break;
                }
                Err(e) => {
                    tracing::warn!(video_id = %c.video.correlation_id, error = %e, "watchdog: retry not sent");
                }
            }
        }
        tracing::info!(
            checked = report.checked,
            retried = report.retried,
            skipped_live = report.skipped_live,
            skipped_recent = report.skipped_recent,
            "watchdog round"
        );
        report
    }

    async fn retry(&self, correlation_id: &str, idle_s: u64) -> Result<(), ApiError> {
        let internal = |e: &dyn std::fmt::Display| ApiError::Internal(e.to_string());
        let vid = Ulid::try_from(correlation_id)
            .map(VideoId)
            .map_err(|e| internal(&e))?;
        let cmd = JobRetryV1 {
            orphaned: true,
            video_id: vid.clone(),
            stage: JobStage::Encode,
            requested_by: UserName::try_from(WATCHDOG_REQUESTER).map_err(|e| internal(&e))?,
            profile: None,
            reason: Some(
                JobRetryV1Reason::from_str(&format!(
                    "watchdog: no event or progress for {idle_s} s"
                ))
                .map_err(|e| internal(&e))?,
            ),
        };
        send(&self.state, cmd, EventContext::for_video(&vid)).await?;
        Ok(())
    }

    /// Runs [`Watchdog::tick`] every `interval_s` (re-read each round) until `shutdown`.
    pub fn spawn(self: Arc<Self>, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let interval = self.state.stuck_policy.get().watchdog.interval_s.max(1) as u64;
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(interval)) => {
                        self.tick().await;
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Duration = Duration::from_secs(900);

    fn t(s: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(s)
    }

    fn at(s: u64) -> DateTime<Utc> {
        DateTime::<Utc>::from(t(s))
    }

    #[test]
    fn orphaned_when_all_conditions_hold() {
        assert!(is_orphaned(t(10_000), at(1_000), None, L, L));
        assert!(is_orphaned(t(10_000), at(1_000), Some(t(1_000)), L * 2, L));
    }

    #[test]
    fn recent_event_is_not_orphaned() {
        // Age exactly `liveness` is still fine, one second more is not.
        assert!(!is_orphaned(t(10_000), at(10_000 - 900), None, L, L));
        assert!(is_orphaned(t(10_000), at(10_000 - 901), None, L, L));
        // Event in the future (clock skew) counts as fresh.
        assert!(!is_orphaned(t(10_000), at(10_100), None, L, L));
    }

    #[test]
    fn live_progress_is_not_orphaned() {
        assert!(!is_orphaned(t(10_000), at(1_000), Some(t(10_000)), L, L));
        assert!(!is_orphaned(
            t(10_000),
            at(1_000),
            Some(t(10_000 - 900)),
            L,
            L
        ));
        assert!(is_orphaned(
            t(10_000),
            at(1_000),
            Some(t(10_000 - 901)),
            L,
            L
        ));
    }

    #[test]
    fn short_uptime_is_not_orphaned() {
        assert!(!is_orphaned(
            t(10_000),
            at(1_000),
            None,
            Duration::from_secs(899),
            L
        ));
        assert!(is_orphaned(
            t(10_000),
            at(1_000),
            None,
            Duration::from_secs(900),
            L
        ));
    }
}
