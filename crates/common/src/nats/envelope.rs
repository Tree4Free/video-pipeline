//! Umschlag bauen (Design-Doc 4.2). Die Typen stammen aus `generated`.

use chrono::{DateTime, TimeZone, Utc};

use super::NatsError;
use crate::generated::{Envelope, EnvelopeSource, EnvelopeSubject, EnvelopeType, Ulid, VideoId};
use crate::message::Message;

/// Erzeuger eines Events: `<service>@<host>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source(EnvelopeSource);

impl Source {
    /// `instance` wird auf `[A-Za-z0-9._-]` bereinigt.
    pub fn new(service: &str, instance: &str) -> Result<Self, NatsError> {
        let host: String = instance
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let host = host.trim_start_matches(['.', '_', '-']);
        let host = if host.is_empty() { "localhost" } else { host };
        let value = format!("{service}@{host}");
        EnvelopeSource::try_from(value.as_str())
            .map(Self)
            .map_err(|e| NatsError::Config(format!("ungültige Quelle {value:?}: {e}")))
    }

    /// Host aus `VP_INSTANCE`, sonst `HOSTNAME` bzw. `/etc/hostname`.
    pub fn from_env(service: &str) -> Result<Self, NatsError> {
        let instance = std::env::var("VP_INSTANCE")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var("HOSTNAME").ok().filter(|v| !v.is_empty()))
            .or_else(|| {
                std::fs::read_to_string("/etc/hostname")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "localhost".into());
        Self::new(service, &instance)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Herkunft eines neuen Events: Korrelation, Verursacher, betroffenes Objekt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventContext {
    pub correlation_id: Option<Ulid>,
    pub causation_id: Option<Ulid>,
    pub subject: Option<String>,
}

impl EventContext {
    /// Ursprungs-Event ohne Vorgänger.
    pub fn origin() -> Self {
        Self::default()
    }

    /// Folge-Event: übernimmt die Korrelation, `causation_id` ist die ID des Auslösers.
    pub fn caused_by(env: &Envelope) -> Self {
        Self {
            correlation_id: env.correlation_id.clone(),
            causation_id: Some(env.id.clone()),
            subject: None,
        }
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    pub fn with_correlation(mut self, id: Ulid) -> Self {
        self.correlation_id = Some(id);
        self
    }

    /// Video-Event: `correlation_id` = Video-ID, `subject` = `video/<id>`.
    pub fn for_video(video_id: &VideoId) -> Self {
        Self {
            correlation_id: Some(video_id.0.clone()),
            causation_id: None,
            subject: Some(format!("video/{}", video_id.0.as_str())),
        }
    }
}

/// New ULID in the schema type.
///
/// Monotonic within the process: two events a service emits in the same millisecond (e.g.
/// `video.unique` and `sort.requested`) keep their emission order in the catalog timeline,
/// which sorts by `time, id`. Random ULIDs would order them arbitrarily.
pub(crate) fn new_ulid() -> Ulid {
    static GENERATOR: std::sync::Mutex<ulid::Generator> =
        std::sync::Mutex::new(ulid::Generator::new());
    let id = GENERATOR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .generate()
        // overflow of the 80 random bits within one millisecond: practically impossible
        .unwrap_or_else(|_| ulid::Ulid::generate());
    Ulid::try_from(id.to_string().as_str()).expect("ulid::Ulid ist gültig")
}

fn now_millis() -> DateTime<Utc> {
    Utc.timestamp_millis_opt(Utc::now().timestamp_millis())
        .single()
        .unwrap_or_else(Utc::now)
}

/// Baut den Umschlag mit neuer ULID und aktueller Zeit (UTC, Millisekunden).
pub fn build_envelope<M: Message>(
    payload: &M,
    source: &Source,
    ctx: &EventContext,
) -> Result<Envelope, NatsError> {
    let data = match serde_json::to_value(payload)? {
        serde_json::Value::Object(map) => map,
        other => {
            return Err(NatsError::Publish(format!(
                "Payload von {} ist kein Objekt: {other}",
                M::TYPE
            )));
        }
    };
    let subject = ctx
        .subject
        .as_deref()
        .map(EnvelopeSubject::try_from)
        .transpose()
        .map_err(|e| NatsError::Publish(format!("ungültiges subject: {e}")))?;
    Ok(Envelope {
        id: new_ulid(),
        type_: EnvelopeType::try_from(M::TYPE).map_err(|e| NatsError::Publish(e.to_string()))?,
        version: std::num::NonZeroU64::new(u64::from(M::VERSION))
            .ok_or_else(|| NatsError::Publish("Version 0".into()))?,
        source: source.0.clone(),
        time: now_millis(),
        subject,
        correlation_id: ctx.correlation_id.clone(),
        causation_id: ctx.causation_id.clone(),
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::VideoProbedV1;

    #[test]
    fn new_ulid_is_monotonic_within_the_process() {
        let ids: Vec<String> = (0..1000).map(|_| new_ulid().to_string()).collect();
        assert!(
            ids.windows(2).all(|w| w[0] < w[1]),
            "ULIDs not strictly increasing"
        );
    }

    fn probed() -> VideoProbedV1 {
        let v: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../schemas/examples/video.probed.v1.json"
        ))
        .unwrap();
        serde_json::from_value(v["data"].clone()).unwrap()
    }

    #[test]
    fn build_envelope_sets_type_version_source() {
        let src = Source::new("analyzer", "nas-01").unwrap();
        let env = build_envelope(&probed(), &src, &EventContext::origin()).unwrap();
        assert_eq!(&**env.type_, "video.probed");
        assert_eq!(env.version.get(), 1);
        assert_eq!(&**env.source, "analyzer@nas-01");
        assert!(env.correlation_id.is_none() && env.causation_id.is_none());
        assert_eq!(env.time.timestamp_subsec_nanos() % 1_000_000, 0);
    }

    #[test]
    fn source_sanitizes_host() {
        assert_eq!(
            Source::new("encoder", "Mac Mini!").unwrap().as_str(),
            "encoder@Mac-Mini-"
        );
        assert_eq!(
            Source::new("encoder", "").unwrap().as_str(),
            "encoder@localhost"
        );
        assert!(Source::new("unbekannt", "x").is_err());
    }

    #[test]
    fn event_context_caused_by_copies_correlation() {
        let src = Source::new("analyzer", "h").unwrap();
        let vid = VideoId(new_ulid());
        let first = build_envelope(&probed(), &src, &EventContext::for_video(&vid)).unwrap();
        assert_eq!(first.correlation_id, Some(vid.0.clone()));
        assert_eq!(
            first.subject.as_deref().map(|s| s.as_str()),
            Some(format!("video/{vid}").as_str())
        );
        let ctx = EventContext::caused_by(&first).with_subject("video/x");
        assert_eq!(ctx.correlation_id, Some(vid.0.clone()));
        assert_eq!(ctx.causation_id, Some(first.id.clone()));
        let second = build_envelope(&probed(), &src, &ctx).unwrap();
        assert_eq!(second.causation_id, Some(first.id.clone()));
    }
}
