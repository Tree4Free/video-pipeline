//! Abbildung von DB-Zeilen auf API-Objekte und gemeinsame Hilfen.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use super::error::ApiError;
use crate::db::events::EventRecord;

/// `EventEnvelope` (Design-Doc 4.2) aus einer Event-Zeile. Optionale Felder
/// (`subject`, `correlation_id`, `causation_id`) entfallen, wenn sie `NULL` sind.
pub fn envelope(rec: EventRecord) -> Result<Value, ApiError> {
    let data: Value = serde_json::from_str(&rec.data)
        .map_err(|e| ApiError::Internal(format!("event {} has invalid data: {e}", rec.id)))?;
    let mut m = Map::new();
    m.insert("id".into(), json!(rec.id));
    m.insert("type".into(), json!(rec.r#type));
    m.insert("version".into(), json!(rec.version));
    m.insert("source".into(), json!(rec.source));
    m.insert("time".into(), json!(rec.time));
    for (key, value) in [
        ("subject", rec.subject),
        ("correlation_id", rec.correlation_id),
        ("causation_id", rec.causation_id),
    ] {
        if let Some(v) = value {
            m.insert(key.into(), Value::String(v));
        }
    }
    m.insert("data".into(), data);
    Ok(Value::Object(m))
}

/// Wandelt einen RFC-3339-Zeitstempel in das gespeicherte Format (UTC, Millisekunden).
pub fn normalize_rfc3339(s: &str) -> Result<String, ApiError> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| {
            t.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        })
        .map_err(|_| ApiError::bad_request(format!("invalid timestamp {s:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rfc3339_converts_to_utc_millis() {
        assert_eq!(
            normalize_rfc3339("2026-01-01T02:00:00+02:00").unwrap(),
            "2026-01-01T00:00:00.000Z"
        );
        assert_eq!(
            normalize_rfc3339("2026-01-01T00:00:00.5Z").unwrap(),
            "2026-01-01T00:00:00.500Z"
        );
    }

    #[test]
    fn normalize_rfc3339_rejects_garbage() {
        assert!(normalize_rfc3339("yesterday").is_err());
        assert!(normalize_rfc3339("2026-01-01").is_err());
    }

    #[test]
    fn envelope_omits_null_optionals() {
        let rec = EventRecord {
            id: "01A".into(),
            r#type: "t".into(),
            version: 1,
            source: "s@h".into(),
            time: "2026-01-01T00:00:00.000Z".into(),
            subject: None,
            correlation_id: Some("c".into()),
            causation_id: None,
            data: r#"{"a":1}"#.into(),
        };
        let v = envelope(rec).unwrap();
        assert!(v.get("subject").is_none());
        assert!(v.get("causation_id").is_none());
        assert_eq!(v["correlation_id"], "c");
        assert_eq!(v["data"]["a"], 1);
    }

    #[test]
    fn envelope_rejects_invalid_data() {
        let rec = EventRecord {
            id: "01A".into(),
            r#type: "t".into(),
            version: 1,
            source: "s".into(),
            time: "x".into(),
            subject: None,
            correlation_id: None,
            causation_id: None,
            data: "not json".into(),
        };
        assert!(matches!(envelope(rec), Err(ApiError::Internal(_))));
    }
}
