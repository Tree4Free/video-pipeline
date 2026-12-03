//! „Hängende“ Videos: Zwischenzustand ohne neues Event seit länger als das Zeitlimit
//! (`CatalogConfig.stuck_jobs`, Design-Doc 9).
//!
//! Die letzte Aktivität eines Videos ist das jüngste Event seiner `correlation_id`
//! (ersatzweise `updated_at`). DUPLICATE und UNORGANIZED warten auf den Nutzer und
//! zählen nie als hängend.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::Connection;
use rusqlite::types::Value;
use tokio_util::sync::CancellationToken;
use vp_common::config::ConfigWatch;
use vp_common::generated::{
    CatalogConfig, CatalogConfigIntermediateState as Cfg, StuckJobsConfig, StuckJobsWatchdogConfig,
};

use super::videos::{COLUMNS, EncodeStatus, Video, VideoStatus, map_row};
use super::{Page, PageRequest, Result};

/// Zustände, die überhaupt als hängend gelten können (Schema `IntermediateState`).
const INTERMEDIATE: [VideoStatus; 9] = [
    VideoStatus::Discovered,
    VideoStatus::Ingested,
    VideoStatus::Probed,
    VideoStatus::HashQueued,
    VideoStatus::Hashed,
    VideoStatus::SortQueued,
    VideoStatus::EncodeQueued,
    VideoStatus::Encoding,
    VideoStatus::Verified,
];

fn status_of(s: Cfg) -> VideoStatus {
    match s {
        Cfg::Discovered => VideoStatus::Discovered,
        Cfg::Ingested => VideoStatus::Ingested,
        Cfg::Probed => VideoStatus::Probed,
        Cfg::HashQueued => VideoStatus::HashQueued,
        Cfg::Hashed => VideoStatus::Hashed,
        Cfg::SortQueued => VideoStatus::SortQueued,
        Cfg::EncodeQueued => VideoStatus::EncodeQueued,
        Cfg::Encoding => VideoStatus::Encoding,
        Cfg::Verified => VideoStatus::Verified,
    }
}

/// `(state, queue state it inherits settings from)`.
///
/// The catalog never sees `hash.requested` (work queue `VP_HASH`), so a video waiting for
/// its hash job stays in `PROBED` instead of `HASH_QUEUED`. `PROBED` therefore follows the
/// `HASH_QUEUED` settings unless it has its own.
const QUEUE_ALIASES: [(VideoStatus, VideoStatus); 1] =
    [(VideoStatus::Probed, VideoStatus::HashQueued)];

#[derive(Debug, Clone, PartialEq)]
pub struct StuckPolicy {
    pub default_timeout_s: u64,
    pub state_timeouts_s: HashMap<VideoStatus, u64>,
    pub ignored: Vec<VideoStatus>,
    /// Orphaned-encode watchdog settings (`stuck_jobs.watchdog`, defaults when omitted).
    pub watchdog: StuckJobsWatchdogConfig,
}

impl StuckPolicy {
    pub fn from_config(cfg: &CatalogConfig) -> Self {
        let d = StuckJobsConfig::default();
        let s = cfg.stuck_jobs.as_ref().unwrap_or(&d);
        let mut state_timeouts_s: HashMap<VideoStatus, u64> = s
            .state_timeouts_s
            .iter()
            .map(|(k, v)| (status_of(*k), (*v).max(0) as u64))
            .collect();
        let mut ignored: Vec<VideoStatus> =
            s.ignored_states.iter().map(|k| status_of(*k)).collect();
        for (alias, queue) in QUEUE_ALIASES {
            if !state_timeouts_s.contains_key(&alias)
                && let Some(t) = state_timeouts_s.get(&queue).copied()
            {
                state_timeouts_s.insert(alias, t);
            }
            if ignored.contains(&queue) && !ignored.contains(&alias) {
                ignored.push(alias);
            }
        }
        Self {
            default_timeout_s: s.default_timeout_s.max(0) as u64,
            state_timeouts_s,
            ignored,
            watchdog: s.watchdog.clone().unwrap_or_default(),
        }
    }

    fn timeout(&self, s: VideoStatus) -> u64 {
        self.state_timeouts_s
            .get(&s)
            .copied()
            .unwrap_or(self.default_timeout_s)
    }

    /// Überwachte Zustände mit ihrem Zeitlimit.
    fn watched(&self) -> impl Iterator<Item = (VideoStatus, u64)> + '_ {
        INTERMEDIATE
            .into_iter()
            .filter(|s| !self.ignored.contains(s))
            .map(|s| (s, self.timeout(s)))
    }
}

impl Default for StuckPolicy {
    fn default() -> Self {
        Self::from_config(&CatalogConfig {
            stuck_jobs: None,
            logs: None,
        })
    }
}

/// Current stuck-job rules, updated when the `catalog` config changes.
///
/// Readers take one snapshot per request via [`SharedStuckPolicy::get`].
#[derive(Debug, Clone, Default)]
pub struct SharedStuckPolicy(Arc<RwLock<Arc<StuckPolicy>>>);

impl SharedStuckPolicy {
    pub fn new(policy: StuckPolicy) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(policy))))
    }

    /// Cheap snapshot of the current rules.
    pub fn get(&self) -> Arc<StuckPolicy> {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set(&self, policy: StuckPolicy) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(policy);
    }

    /// Rebuilds the rules from a catalog config.
    pub fn apply_config(&self, cfg: &CatalogConfig) {
        self.set(StuckPolicy::from_config(cfg));
    }

    /// Follows the `catalog` config until `shutdown`.
    pub fn follow(&self, watch: ConfigWatch<CatalogConfig>, shutdown: CancellationToken) {
        let shared = self.clone();
        tokio::spawn(async move {
            let mut rx = watch.subscribe();
            shared.apply_config(&rx.borrow().value);
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let policy = StuckPolicy::from_config(&rx.borrow_and_update().value);
                        tracing::info!(
                            default_timeout_s = policy.default_timeout_s,
                            ignored = policy.ignored.len(),
                            "stuck job rules updated"
                        );
                        shared.set(policy);
                    }
                }
            }
            drop(watch);
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StalledVideo {
    pub video: Video,
    pub last_event_at: String,
}

const LAST_EVENT: &str = "COALESCE((SELECT MAX(e.time) FROM events e \
     WHERE e.correlation_id = videos.correlation_id), updated_at)";

/// `WHERE`-Teil mit Parametern; `None`, wenn kein Zustand überwacht wird.
pub(crate) fn condition(now: DateTime<Utc>, policy: &StuckPolicy) -> Option<(String, Vec<Value>)> {
    let mut parts = Vec::new();
    let mut params = Vec::new();
    for (status, timeout) in policy.watched() {
        let cutoff = now - Duration::seconds(i64::try_from(timeout).unwrap_or(i64::MAX / 4));
        parts.push(format!("(status = ? AND {LAST_EVENT} < ?)"));
        params.push(Value::Text(status.as_str().into()));
        params.push(Value::Text(
            cutoff.to_rfc3339_opts(SecondsFormat::Millis, true),
        ));
    }
    (!parts.is_empty()).then(|| (format!("({})", parts.join(" OR ")), params))
}

/// Videos with `encode_status` `ENCODING` (whatever their video status) whose last event is
/// older than `liveness_s`, oldest first.
///
/// Candidates for the orphaned-encode watchdog; whether an encoder still reports progress
/// is decided by the caller (live progress is in memory only).
pub fn encoding_candidates(
    conn: &Connection,
    now: DateTime<Utc>,
    liveness_s: u64,
) -> Result<Vec<StalledVideo>> {
    let cutoff = now - Duration::seconds(i64::try_from(liveness_s).unwrap_or(i64::MAX / 4));
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS}, {LAST_EVENT} AS last_event_at FROM videos \
         WHERE encode_status = ? AND {LAST_EVENT} < ? ORDER BY last_event_at, id"
    ))?;
    let items = stmt
        .query_map(
            rusqlite::params![
                EncodeStatus::Encoding.as_str(),
                cutoff.to_rfc3339_opts(SecondsFormat::Millis, true)
            ],
            |r| {
                Ok(StalledVideo {
                    video: map_row(r)?,
                    last_event_at: r.get("last_event_at")?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(items)
}

/// Time of the video's latest event (`updated_at` if it has none); `None` for unknown ids.
pub fn last_event_at(conn: &Connection, video_id: i64) -> Result<Option<String>> {
    let mut stmt = conn.prepare(&format!("SELECT {LAST_EVENT} FROM videos WHERE id = ?"))?;
    let mut rows = stmt.query_map([video_id], |r| r.get::<_, String>(0))?;
    Ok(rows.next().transpose()?)
}

/// Hängende Videos, am längsten ohne Event zuerst.
pub fn stalled(
    conn: &Connection,
    now: DateTime<Utc>,
    policy: &StuckPolicy,
    page: PageRequest,
) -> Result<Page<StalledVideo>> {
    let total = count_stalled(conn, now, policy)?;
    let mut items = Vec::new();
    if let Some((cond, mut params)) = condition(now, policy) {
        params.push(Value::Integer(page.effective_limit()));
        params.push(Value::Integer(page.effective_offset()));
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS}, {LAST_EVENT} AS last_event_at FROM videos WHERE {cond} \
             ORDER BY last_event_at, id LIMIT ? OFFSET ?"
        ))?;
        items = stmt
            .query_map(rusqlite::params_from_iter(params), |r| {
                Ok(StalledVideo {
                    video: map_row(r)?,
                    last_event_at: r.get("last_event_at")?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(Page {
        items,
        total,
        limit: page.limit,
        offset: page.offset,
    })
}

pub fn count_stalled(conn: &Connection, now: DateTime<Utc>, policy: &StuckPolicy) -> Result<u64> {
    let Some((cond, params)) = condition(now, policy) else {
        return Ok(0);
    };
    let n: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM videos WHERE {cond}"),
        rusqlite::params_from_iter(params),
        |r| r.get(0),
    )?;
    Ok(n as u64)
}

pub fn is_stalled(
    conn: &Connection,
    video: &Video,
    now: DateTime<Utc>,
    policy: &StuckPolicy,
) -> Result<bool> {
    let Some((cond, mut params)) = condition(now, policy) else {
        return Ok(false);
    };
    params.push(Value::Integer(video.id));
    let n: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM videos WHERE {cond} AND id = ?"),
        rusqlite::params_from_iter(params),
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(v: serde_json::Value) -> CatalogConfig {
        serde_json::from_value(serde_json::json!({ "stuck_jobs": v })).unwrap()
    }

    #[test]
    fn watchdog_defaults_apply_when_omitted() {
        let c = cfg(serde_json::json!({}));
        assert!(c.stuck_jobs.unwrap().watchdog.is_none());
        let w: vp_common::generated::StuckJobsWatchdogConfig =
            serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(w.enabled);
        assert_eq!(
            (w.encoding_liveness_s, w.max_auto_retries, w.interval_s),
            (900, 2, 60)
        );
    }

    #[test]
    fn old_job_retry_payload_defaults_orphaned_to_false() {
        let r: vp_common::generated::JobRetryV1 = serde_json::from_value(serde_json::json!({
            "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V",
            "stage": "encode",
            "requested_by": "admin"
        }))
        .unwrap();
        assert!(!r.orphaned);
    }

    #[test]
    fn shared_policy_set_get_and_apply_config() {
        let shared = SharedStuckPolicy::default();
        assert_eq!(*shared.get(), StuckPolicy::default());
        let before = shared.get();

        shared.apply_config(&cfg(serde_json::json!({
            "default_timeout_s": 42,
            "ignored_states": ["PROBED"],
            "state_timeouts_s": {"HASHED": 7}
        })));
        let now = shared.get();
        assert_eq!(now.default_timeout_s, 42);
        assert_eq!(now.ignored, [VideoStatus::Probed]);
        assert_eq!(now.state_timeouts_s[&VideoStatus::Hashed], 7);
        // Earlier snapshots stay unchanged.
        assert_eq!(*before, StuckPolicy::default());

        let other = shared.clone();
        other.set(StuckPolicy::default());
        assert_eq!(*shared.get(), StuckPolicy::default());
    }

    fn db_with(videos: &[(&str, VideoStatus, &str)]) -> (crate::db::Writer, crate::db::Readers) {
        let (w, r) = crate::db::open_in_memory(1).unwrap();
        for (corr, status, at) in videos {
            let nv = crate::db::videos::NewVideo {
                correlation_id: (*corr).into(),
                original_name: "x.mkv".into(),
                origin: "manual".into(),
                origin_ref: None,
                status: *status,
                sha256_original: (*corr).into(),
                created_at: (*at).into(),
            };
            w.call_blocking(move |c| crate::db::videos::insert(c, &nv))
                .unwrap();
        }
        (w, r)
    }

    #[test]
    fn encoding_candidates_use_encode_status_not_video_status() {
        let now: DateTime<Utc> = "2026-06-01T12:00:00Z".parse().unwrap();
        let (w, r) = db_with(&[
            // v0.7: stored video whose encode runs.
            (
                "01JD7W3K5Q8Z9X2M4N6P8R0T1A",
                VideoStatus::Stored,
                "2026-06-01T10:00:00.000Z",
            ),
            (
                "01JD7W3K5Q8Z9X2M4N6P8R0T1B",
                VideoStatus::Unorganized,
                "2026-06-01T11:59:00.000Z",
            ),
            // Waiting encode: legitimately long, never a candidate.
            (
                "01JD7W3K5Q8Z9X2M4N6P8R0T1C",
                VideoStatus::Stored,
                "2026-06-01T10:00:00.000Z",
            ),
            (
                "01JD7W3K5Q8Z9X2M4N6P8R0T1D",
                VideoStatus::Stored,
                "2026-06-01T09:00:00.000Z",
            ),
            // Old flow: video status ENCODING without encode_status is not watched any more.
            (
                "01JD7W3K5Q8Z9X2M4N6P8R0T1E",
                VideoStatus::Encoding,
                "2026-06-01T08:00:00.000Z",
            ),
        ]);
        w.call_blocking(|c| {
            for (id, status) in [
                (1, EncodeStatus::Encoding),
                (2, EncodeStatus::Encoding),
                (3, EncodeStatus::Queued),
                (4, EncodeStatus::Encoding),
            ] {
                crate::db::videos::set_encode_status(
                    c,
                    id,
                    status,
                    None,
                    "2026-06-01T00:00:00.000Z",
                    None,
                )?;
            }
            // `set_encode_status` moved `updated_at`; restore the fixture times.
            for (id, at) in [
                (1, "2026-06-01T10:00:00.000Z"),
                (2, "2026-06-01T11:59:00.000Z"),
                (3, "2026-06-01T10:00:00.000Z"),
                (4, "2026-06-01T09:00:00.000Z"),
            ] {
                c.execute("UPDATE videos SET updated_at = ?2 WHERE id = ?1", (id, at))?;
            }
            Ok(())
        })
        .unwrap();
        let got = r
            .read_blocking(|c| encoding_candidates(c, now, 900))
            .unwrap();
        let ids: Vec<_> = got
            .iter()
            .map(|s| s.video.correlation_id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["01JD7W3K5Q8Z9X2M4N6P8R0T1D", "01JD7W3K5Q8Z9X2M4N6P8R0T1A"],
            "oldest first, only encode_status ENCODING older than the window"
        );
        assert_eq!(got[0].last_event_at, "2026-06-01T09:00:00.000Z");
    }

    #[test]
    fn sort_queued_is_stalled_after_timeout_unless_ignored() {
        let now: DateTime<Utc> = "2026-06-01T12:00:00Z".parse().unwrap();
        let (_w, r) = db_with(&[
            (
                "01JD7W3K5Q8Z9X2M4N6P8R0T1A",
                VideoStatus::SortQueued,
                "2026-06-01T10:00:00.000Z",
            ),
            (
                "01JD7W3K5Q8Z9X2M4N6P8R0T1B",
                VideoStatus::SortQueued,
                "2026-06-01T11:59:00.000Z",
            ),
        ]);
        let policy = StuckPolicy::from_config(&cfg(serde_json::json!({
            "default_timeout_s": 3600,
            "state_timeouts_s": {"SORT_QUEUED": 600}
        })));
        let n = r
            .read_blocking(move |c| count_stalled(c, now, &policy))
            .unwrap();
        assert_eq!(
            n, 1,
            "only the video waiting longer than the SORT_QUEUED timeout"
        );
        let ignored = StuckPolicy::from_config(&cfg(serde_json::json!({
            "default_timeout_s": 3600,
            "ignored_states": ["SORT_QUEUED"]
        })));
        let n = r
            .read_blocking(move |c| count_stalled(c, now, &ignored))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn last_event_at_falls_back_to_updated_at() {
        let (_w, r) = db_with(&[(
            "01JD7W3K5Q8Z9X2M4N6P8R0T1A",
            VideoStatus::Encoding,
            "2026-06-01T10:00:00.000Z",
        )]);
        let known = r.read_blocking(|c| last_event_at(c, 1)).unwrap();
        assert_eq!(known.as_deref(), Some("2026-06-01T10:00:00.000Z"));
        assert_eq!(r.read_blocking(|c| last_event_at(c, 99)).unwrap(), None);
    }

    #[test]
    fn policy_carries_watchdog_settings_with_defaults() {
        let d = StuckPolicy::default().watchdog;
        assert_eq!(
            (
                d.enabled,
                d.encoding_liveness_s,
                d.max_auto_retries,
                d.interval_s
            ),
            (true, 900, 2, 60)
        );
        let p = StuckPolicy::from_config(&cfg(serde_json::json!({
            "watchdog": { "enabled": false, "encoding_liveness_s": 120, "max_auto_retries": 4 }
        })));
        assert!(!p.watchdog.enabled);
        assert_eq!(
            (p.watchdog.encoding_liveness_s, p.watchdog.max_auto_retries),
            (120, 4)
        );
    }
}
