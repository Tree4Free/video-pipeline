//! Detects a projection that is stuck on one event and reports it as `degraded`.
//!
//! The consumer uses `max_ack_pending: 1` and `max_deliver: -1`, so a permanently failing event
//! blocks the ordered stream forever. After [`STALL_FAILURES`] consecutive failures of the same
//! event spanning at least [`STALL_AFTER`], the service reports `degraded` with the reason.

use std::time::{Duration, Instant};

/// Consecutive failures of the same event before `degraded` is reported.
pub const STALL_FAILURES: u32 = 3;
/// Minimum time between the first failure and the report.
pub const STALL_AFTER: Duration = Duration::from_secs(60);
/// Minimum interval between refreshes of an already reported reason.
pub const REFRESH_EVERY: Duration = Duration::from_secs(60);
const MAX_REASON_CHARS: usize = 200;

#[derive(Debug, Default)]
pub struct StallTracker {
    event_id: Option<String>,
    first_failure: Option<Instant>,
    failures: u32,
    reported: bool,
    last_reason: Option<String>,
    last_report: Option<Instant>,
}

impl StallTracker {
    /// Records a failure. Returns the reason to report as `degraded`, if it is to be (re)sent.
    pub fn on_failure(
        &mut self,
        event_id: &str,
        subject: &str,
        error: &str,
        now: Instant,
    ) -> Option<String> {
        if self.event_id.as_deref() != Some(event_id) {
            // A different event: restart counting; a reported state stays until success.
            self.event_id = Some(event_id.to_owned());
            self.first_failure = Some(now);
            self.failures = 0;
        }
        self.failures += 1;
        let first = self.first_failure.unwrap_or(now);
        let elapsed = now.saturating_duration_since(first);
        if self.failures < STALL_FAILURES || elapsed < STALL_AFTER {
            return None;
        }
        let reason = truncate(format!(
            "projection stalled for {} min at event {event_id} ({subject}): {error}",
            elapsed.as_secs() / 60
        ));
        let changed_error = self
            .last_reason
            .as_deref()
            .is_none_or(|prev| error_part(prev) != error_part(&reason));
        let due = self
            .last_report
            .is_none_or(|t| now.saturating_duration_since(t) >= REFRESH_EVERY);
        if self.reported && !changed_error && !due {
            return None;
        }
        self.reported = true;
        self.last_reason = Some(reason.clone());
        self.last_report = Some(now);
        Some(reason)
    }

    /// Records a success. `true` if `degraded` was reported and must be cleared.
    pub fn on_success(&mut self) -> bool {
        let was_reported = self.reported;
        *self = Self::default();
        was_reported
    }
}

fn error_part(reason: &str) -> &str {
    reason.split_once("): ").map_or(reason, |(_, e)| e)
}

fn truncate(s: String) -> String {
    if s.chars().count() <= MAX_REASON_CHARS {
        return s;
    }
    let mut t: String = s.chars().take(MAX_REASON_CHARS - 1).collect();
    t.push('…');
    t
}

/// Feeds one projection result into the tracker and calls `report` on state changes
/// (`Some(reason)` = degraded, `None` = recovered).
pub fn handle_result(
    tracker: &mut StallTracker,
    event_id: &str,
    subject: &str,
    result: Result<(), &str>,
    now: Instant,
    report: &mut impl FnMut(Option<String>),
) {
    match result {
        Ok(()) => {
            if tracker.on_success() {
                tracing::info!("projection recovered");
                report(None);
            }
        }
        Err(e) => {
            if let Some(reason) = tracker.on_failure(event_id, subject, e, now) {
                tracing::error!(%reason, "projection degraded");
                report(Some(reason));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "vp.video.probed";

    #[test]
    fn needs_both_thresholds() {
        let t0 = Instant::now();
        let mut t = StallTracker::default();
        assert!(t.on_failure("e1", S, "db locked", t0).is_none());
        assert!(
            t.on_failure("e1", S, "db locked", t0 + Duration::from_secs(5))
                .is_none()
        );
        // 3 failures but < 60 s
        assert!(
            t.on_failure("e1", S, "db locked", t0 + Duration::from_secs(10))
                .is_none()
        );
        let r = t
            .on_failure("e1", S, "db locked", t0 + Duration::from_secs(61))
            .expect("degraded");
        assert!(r.contains("e1") && r.contains(S) && r.contains("db locked"));
    }

    #[test]
    fn single_failure_never_reports() {
        let t0 = Instant::now();
        let mut t = StallTracker::default();
        assert!(
            t.on_failure("e1", S, "x", t0 + Duration::from_secs(600))
                .is_none()
        );
    }

    #[test]
    fn new_event_resets_counting() {
        let t0 = Instant::now();
        let mut t = StallTracker::default();
        t.on_failure("e1", S, "x", t0);
        t.on_failure("e1", S, "x", t0 + Duration::from_secs(30));
        assert!(
            t.on_failure("e2", S, "x", t0 + Duration::from_secs(90))
                .is_none()
        );
        assert!(
            t.on_failure("e2", S, "x", t0 + Duration::from_secs(100))
                .is_none()
        );
        assert!(
            t.on_failure("e2", S, "x", t0 + Duration::from_secs(120))
                .is_none()
        );
        assert!(
            t.on_failure("e2", S, "x", t0 + Duration::from_secs(151))
                .is_some()
        );
    }

    #[test]
    fn refresh_is_rate_limited() {
        let t0 = Instant::now();
        let mut t = StallTracker::default();
        for s in [0, 30, 60] {
            t.on_failure("e1", S, "x", t0 + Duration::from_secs(s));
        }
        assert!(t.reported);
        assert!(
            t.on_failure("e1", S, "x", t0 + Duration::from_secs(70))
                .is_none()
        );
        assert!(
            t.on_failure("e1", S, "x", t0 + Duration::from_secs(121))
                .is_some()
        );
        // changed error is reported immediately
        assert!(
            t.on_failure("e1", S, "disk full", t0 + Duration::from_secs(122))
                .is_some()
        );
    }

    #[test]
    fn success_clears_only_if_reported() {
        let t0 = Instant::now();
        let mut t = StallTracker::default();
        t.on_failure("e1", S, "x", t0);
        assert!(!t.on_success());
        for s in [0, 30, 61] {
            t.on_failure("e1", S, "x", t0 + Duration::from_secs(s));
        }
        assert!(t.on_success());
        assert!(!t.on_success());
    }

    #[test]
    fn reason_is_truncated() {
        let t0 = Instant::now();
        let mut t = StallTracker::default();
        let long = "y".repeat(500);
        for s in [0, 30, 61] {
            t.on_failure("e1", S, &long, t0 + Duration::from_secs(s));
        }
        let r = t
            .on_failure("e1", S, &long, t0 + Duration::from_secs(200))
            .unwrap();
        assert!(r.chars().count() <= MAX_REASON_CHARS);
    }

    #[test]
    fn handle_result_reports_and_recovers() {
        let t0 = Instant::now();
        let mut t = StallTracker::default();
        let mut seen: Vec<Option<String>> = Vec::new();
        let mut report = |r| seen.push(r);
        for s in [0, 30, 61] {
            handle_result(
                &mut t,
                "e1",
                S,
                Err("boom"),
                t0 + Duration::from_secs(s),
                &mut report,
            );
        }
        handle_result(
            &mut t,
            "e1",
            S,
            Ok(()),
            t0 + Duration::from_secs(70),
            &mut report,
        );
        handle_result(
            &mut t,
            "e2",
            S,
            Ok(()),
            t0 + Duration::from_secs(71),
            &mut report,
        );
        assert_eq!(seen.len(), 2);
        assert!(seen[0].as_deref().unwrap().contains("boom"));
        assert!(seen[1].is_none());
    }
}
