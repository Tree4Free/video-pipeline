//! Subscription filters (`docs/api/websocket.md`): fields are ANDed, values within a field
//! are ORed. An empty field does not restrict.

use crate::db::logs::{LogFilter, LogLevel, StoredLog};
use crate::live::events::StoredEvent;
use crate::live::services::ServiceInstance;
use crate::progress::EncodeProgress;

/// Event type of progress messages.
pub const PROGRESS_EVENT_TYPE: &str = "encode.progress";

#[derive(Debug, Clone, PartialEq, Eq)]
enum TypePattern {
    Exact(String),
    /// `encode.*` matches every type starting with `encode.`.
    Prefix(String),
}

impl TypePattern {
    fn parse(s: &str) -> Result<Self, String> {
        let (body, wildcard) = match s.strip_suffix('*') {
            Some(b) => (b, true),
            None => (s, false),
        };
        if body.is_empty() && !wildcard {
            return Err("event type must not be empty".into());
        }
        if body.contains('*') || body.chars().any(char::is_whitespace) {
            return Err(format!(
                "invalid event type pattern '{s}' (`*` only at the end)"
            ));
        }
        Ok(if wildcard {
            Self::Prefix(body.to_owned())
        } else {
            Self::Exact(body.to_owned())
        })
    }

    fn matches(&self, ty: &str) -> bool {
        match self {
            Self::Exact(e) => e == ty,
            Self::Prefix(p) => ty.starts_with(p.as_str()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    event_types: Vec<TypePattern>,
    video_ids: Vec<i64>,
    correlation_ids: Vec<String>,
    services: Vec<String>,
    /// Channel `logs`: `services`, `instance`, `level` and `text` are set.
    log: LogFilter,
}

/// `<service>` of `<service>@<host>`.
fn service_of(source: &str) -> &str {
    source.split_once('@').map_or(source, |(s, _)| s)
}

impl Filter {
    pub fn new(
        event_types: Vec<String>,
        video_ids: Vec<i64>,
        correlation_ids: Vec<String>,
        services: Vec<String>,
    ) -> Result<Self, String> {
        Ok(Self {
            event_types: event_types
                .iter()
                .map(|t| TypePattern::parse(t))
                .collect::<Result<_, _>>()?,
            video_ids,
            correlation_ids,
            log: LogFilter {
                services: services.clone(),
                ..LogFilter::default()
            },
            services,
        })
    }

    /// Adds the filter fields that only apply to the channel `logs`.
    pub fn with_log(
        mut self,
        instance: Option<String>,
        level: Option<LogLevel>,
        text: Option<String>,
    ) -> Self {
        self.log.instance = instance;
        self.log.level = level;
        self.log.text = text;
        self
    }

    /// Whether progress messages need the video's correlation ID to be evaluated.
    pub fn needs_correlation(&self) -> bool {
        !self.correlation_ids.is_empty()
    }

    fn type_ok(&self, ty: &str) -> bool {
        self.event_types.is_empty() || self.event_types.iter().any(|p| p.matches(ty))
    }

    fn service_ok(&self, source: &str) -> bool {
        self.services.is_empty() || self.services.iter().any(|s| s == service_of(source))
    }

    /// Channel `events`: type, video, correlation and service apply.
    pub fn matches_event(&self, ev: &StoredEvent) -> bool {
        let env = &ev.envelope;
        self.type_ok(env.type_.as_str())
            && self.service_ok(env.source.as_str())
            && (self.video_ids.is_empty()
                || ev
                    .video
                    .as_ref()
                    .is_some_and(|v| self.video_ids.contains(&v.id)))
            && (self.correlation_ids.is_empty()
                || env
                    .correlation_id
                    .as_ref()
                    .is_some_and(|c| self.correlation_ids.iter().any(|x| x == c.as_str())))
    }

    /// Channel `logs`: `services`, `instance`, `level` and `text` as in `GET /logs`
    /// (see [`LogFilter::matches`]), plus `video_ids` (resolved video) and `correlation_ids`
    /// (video ULID). `event_types` does not apply.
    pub fn matches_log(&self, log: &StoredLog) -> bool {
        self.log.matches(log)
            && (self.video_ids.is_empty()
                || log.video_id.is_some_and(|v| self.video_ids.contains(&v)))
            && (self.correlation_ids.is_empty()
                || log
                    .video_ulid
                    .as_ref()
                    .is_some_and(|c| self.correlation_ids.contains(c)))
    }

    /// Channel `heartbeats`: only `services` applies.
    pub fn matches_heartbeat(&self, i: &ServiceInstance) -> bool {
        self.services.is_empty() || self.services.contains(&i.service)
    }

    /// Channel `progress`: type (`encode.progress`), video, correlation (`correlation` is the
    /// video's correlation ID) and service apply.
    pub fn matches_progress(&self, p: &EncodeProgress, correlation: Option<&str>) -> bool {
        self.type_ok(PROGRESS_EVENT_TYPE)
            && self.service_ok(&p.instance)
            && (self.video_ids.is_empty() || self.video_ids.contains(&p.video_id))
            && (self.correlation_ids.is_empty()
                || correlation.is_some_and(|c| self.correlation_ids.iter().any(|x| x == c)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::events::VideoShort;
    use serde_json::json;
    use vp_common::generated::Envelope;

    fn event(ty: &str, source: &str, corr: &str, video: Option<i64>) -> StoredEvent {
        let env: Envelope = serde_json::from_value(json!({
            "id": "01JD7X3K9V5T2M8Q4R6W0YBNCE", "type": ty, "version": 1, "source": source,
            "time": "2026-11-23T19:44:12.381Z", "correlation_id": corr, "data": {}
        }))
        .unwrap();
        StoredEvent {
            envelope: env,
            video: video.map(|id| VideoShort {
                id,
                status: "HASHED".into(),
                status_changed: true,
                encode_status: "NONE".into(),
                encode_status_changed: false,
            }),
        }
    }

    const C1: &str = "01JD7W0Q3Z5B8C2N4M6P9R1T3V";
    const C2: &str = "01JD7W0Q3Z5B8C2N4M6P9R1T3W";

    fn f(types: &[&str], videos: &[i64], corr: &[&str], services: &[&str]) -> Filter {
        Filter::new(
            types.iter().map(|s| s.to_string()).collect(),
            videos.to_vec(),
            corr.iter().map(|s| s.to_string()).collect(),
            services.iter().map(|s| s.to_string()).collect(),
        )
        .unwrap()
    }

    #[test]
    fn empty_filter_matches_everything() {
        let e = event("video.hashed", "hash-worker@nas", C1, None);
        assert!(Filter::default().matches_event(&e));
    }

    #[test]
    fn event_types_exact_and_prefix() {
        let ev = |t| event(t, "analyzer@nas", C1, Some(1));
        let flt = f(&["video.*", "encode.completed"], &[], &[], &[]);
        assert!(flt.matches_event(&ev("video.hashed")));
        assert!(flt.matches_event(&ev("encode.completed")));
        assert!(!flt.matches_event(&ev("encode.failed")));
        assert!(!flt.matches_event(&ev("videox.y")));
    }

    #[test]
    fn fields_are_anded_values_ored() {
        let e = event("video.hashed", "hash-worker@nas", C1, Some(4711));
        assert!(f(&[], &[1, 4711], &[], &[]).matches_event(&e));
        assert!(!f(&[], &[1], &[], &[]).matches_event(&e));
        assert!(!f(&[], &[4711], &[], &[]).matches_event(&event("a.b", "analyzer@nas", C1, None)));
        assert!(f(&[], &[], &[C2, C1], &[]).matches_event(&e));
        assert!(!f(&[], &[], &[C2], &[]).matches_event(&e));
        assert!(f(&[], &[], &[], &["hash-worker"]).matches_event(&e));
        assert!(!f(&[], &[], &[], &["encoder"]).matches_event(&e));
        // AND across fields
        assert!(!f(&["video.*"], &[4711], &[C1], &["encoder"]).matches_event(&e));
        assert!(f(&["video.*"], &[4711], &[C1], &["hash-worker"]).matches_event(&e));
    }

    fn progress() -> EncodeProgress {
        EncodeProgress {
            video_id: 4711,
            original_name: None,
            profile: "p".into(),
            instance: "encoder@macmini".into(),
            percent: 1.0,
            fps: None,
            speed: None,
            eta_s: None,
            started_at: "2026-11-23T19:30:00.000Z".into(),
        }
    }

    #[test]
    fn progress_matching() {
        let p = progress();
        assert!(Filter::default().matches_progress(&p, None));
        assert!(f(&["encode.*"], &[4711], &[], &["encoder"]).matches_progress(&p, None));
        assert!(!f(&["video.*"], &[], &[], &[]).matches_progress(&p, None));
        assert!(!f(&[], &[1], &[], &[]).matches_progress(&p, None));
        assert!(!f(&[], &[], &[], &["analyzer"]).matches_progress(&p, None));
        let by_corr = f(&[], &[], &[C1], &[]);
        assert!(by_corr.needs_correlation());
        assert!(by_corr.matches_progress(&p, Some(C1)));
        assert!(!by_corr.matches_progress(&p, Some(C2)));
        assert!(!by_corr.matches_progress(&p, None));
    }

    #[test]
    fn pattern_validation() {
        for bad in ["", "a*b", "*a*", "a b"] {
            assert!(f_try(bad).is_err(), "{bad:?}");
        }
        assert!(f_try("*").is_ok());
        assert!(f_try("encode.*").is_ok());
    }

    fn f_try(p: &str) -> Result<Filter, String> {
        Filter::new(vec![p.into()], vec![], vec![], vec![])
    }

    fn log(level: LogLevel, message: &str, video: Option<i64>, ulid: Option<&str>) -> StoredLog {
        let mut fields = serde_json::Map::new();
        fields.insert("path".into(), json!("/data/Inbox/Clip.mp4"));
        StoredLog {
            id: 1,
            ts: "2026-11-23T19:44:12.381Z".into(),
            service: "encoder".into(),
            instance: "encoder@macmini".into(),
            level,
            target: "vp_encoder".into(),
            message: message.into(),
            fields,
            video_ulid: ulid.map(str::to_owned),
            video_id: video,
        }
    }

    #[test]
    fn log_matching() {
        let l = log(LogLevel::Warn, "Probe Timeout", Some(7), Some(C1));
        assert!(Filter::default().matches_log(&l));
        // services
        assert!(f(&[], &[], &[], &["encoder"]).matches_log(&l));
        assert!(!f(&[], &[], &[], &["analyzer"]).matches_log(&l));
        // instance is exact
        let inst = |i: &str| Filter::default().with_log(Some(i.into()), None, None);
        assert!(inst("encoder@macmini").matches_log(&l));
        assert!(!inst("encoder").matches_log(&l));
        // level is a minimum severity
        let lvl = |v| Filter::default().with_log(None, Some(v), None);
        assert!(lvl(LogLevel::Warn).matches_log(&l));
        assert!(lvl(LogLevel::Info).matches_log(&l));
        assert!(!lvl(LogLevel::Error).matches_log(&l));
        assert!(lvl(LogLevel::Warn).matches_log(&log(LogLevel::Error, "x", None, None)));
        assert!(!lvl(LogLevel::Warn).matches_log(&log(LogLevel::Info, "x", None, None)));
        // text: message and fields, case-insensitive
        let q = |t: &str| Filter::default().with_log(None, None, Some(t.into()));
        assert!(q("timeout").matches_log(&l));
        assert!(q("clip.MP4").matches_log(&l));
        assert!(!q("nothing").matches_log(&l));
        // video_ids against the resolved video; unknown video never matches
        assert!(f(&[], &[1, 7], &[], &[]).matches_log(&l));
        assert!(!f(&[], &[1], &[], &[]).matches_log(&l));
        assert!(!f(&[], &[7], &[], &[]).matches_log(&log(LogLevel::Warn, "x", None, Some(C1))));
        // correlation_ids against the video ULID
        assert!(f(&[], &[], &[C2, C1], &[]).matches_log(&l));
        assert!(!f(&[], &[], &[C2], &[]).matches_log(&l));
        assert!(!f(&[], &[], &[C1], &[]).matches_log(&log(LogLevel::Warn, "x", Some(7), None)));
        // event_types does not apply to logs
        assert!(f(&["video.*"], &[], &[], &[]).matches_log(&l));
        // AND across fields
        let both = f(&[], &[7], &[C1], &["encoder"]).with_log(None, Some(LogLevel::Warn), None);
        assert!(both.matches_log(&l));
        assert!(!both.matches_log(&log(LogLevel::Info, "x", Some(7), Some(C1))));
        assert!(!f(&[], &[7], &[C1], &["analyzer"]).matches_log(&l));
    }
}
