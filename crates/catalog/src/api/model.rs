//! Abbildung von DB-Zeilen auf API-Objekte und gemeinsame Hilfen.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use super::error::ApiError;
use crate::db::events::EventRecord;
use crate::db::videos::{Video, bits_per_pixel};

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

/// `VideoSummary` (OpenAPI). Ergebnisfelder haben Vorrang vor den Quellfeldern.
/// `stalled` entfällt, wenn es `None` ist.
pub fn video_summary(
    v: &Video,
    stalled: Option<bool>,
    title: Option<&str>,
    artist: Option<&(i64, String)>,
) -> Value {
    let mut m = json!({
        "id": v.id,
        "correlation_id": v.correlation_id,
        "original_name": v.original_name,
        "status": v.status.as_str(),
        "encode_status": v.encode_status.as_str(),
        "encode_detail": v.encode_detail,
        "bits_per_pixel": bits_per_pixel(&v.source),
        "stored_path": v.stored_path,
        "artist": artist.map_or(Value::Null, |(id, name)| json!({ "id": id, "name": name })),
        "title": title,
        "duration_s": v.duration_s,
        "width": v.result.width.or(v.source.width),
        "height": v.result.height.or(v.source.height),
        "video_codec": v.result.video_codec.clone().or_else(|| v.source.video_codec.clone()),
        "size_bytes": v.result.size_bytes,
        "src_size_bytes": v.source.size_bytes,
        "created_at": v.created_at,
        "updated_at": v.updated_at,
    });
    if let (Some(s), Some(obj)) = (stalled, m.as_object_mut()) {
        obj.insert("stalled".into(), json!(s));
    }
    m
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
