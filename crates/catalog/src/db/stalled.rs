//! „Hängende“ Videos: Zwischenzustand ohne neues Event seit länger als das Zeitlimit
//! (`CatalogConfig.stuck_jobs`, Design-Doc 9).
//!
//! Die letzte Aktivität eines Videos ist das jüngste Event seiner `correlation_id`
//! (ersatzweise `updated_at`). DUPLICATE und UNORGANIZED warten auf den Nutzer und
//! zählen nie als hängend.

use std::collections::HashMap;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::Connection;
use rusqlite::types::Value;
use vp_common::generated::{CatalogConfig, CatalogConfigIntermediateState as Cfg, StuckJobsConfig};

use super::videos::{COLUMNS, Video, VideoStatus, map_row};
use super::{Page, PageRequest, Result};

/// Zustände, die überhaupt als hängend gelten können (Schema `IntermediateState`).
const INTERMEDIATE: [VideoStatus; 8] = [
    VideoStatus::Discovered,
    VideoStatus::Ingested,
    VideoStatus::Probed,
    VideoStatus::HashQueued,
    VideoStatus::Hashed,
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
        Cfg::EncodeQueued => VideoStatus::EncodeQueued,
        Cfg::Encoding => VideoStatus::Encoding,
        Cfg::Verified => VideoStatus::Verified,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckPolicy {
    pub default_timeout_s: u64,
    pub state_timeouts_s: HashMap<VideoStatus, u64>,
    pub ignored: Vec<VideoStatus>,
}

impl StuckPolicy {
    pub fn from_config(cfg: &CatalogConfig) -> Self {
        let d = StuckJobsConfig::default();
        let s = cfg.stuck_jobs.as_ref().unwrap_or(&d);
        Self {
            default_timeout_s: s.default_timeout_s.max(0) as u64,
            state_timeouts_s: s
                .state_timeouts_s
                .iter()
                .map(|(k, v)| (status_of(*k), (*v).max(0) as u64))
                .collect(),
            ignored: s.ignored_states.iter().map(|k| status_of(*k)).collect(),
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
        Self::from_config(&CatalogConfig { stuck_jobs: None })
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
