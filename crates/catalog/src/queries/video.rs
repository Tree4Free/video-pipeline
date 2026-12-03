//! `vp.catalog.video.get`: Videozeile nach ULID.

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use vp_common::generated::{
    CatalogVideoGetRequestV1, CatalogVideoGetResponseV1, EncodeProfile, Ulid,
};

use super::QueryError;
use crate::db::videos::{self, MediaInfo};

const HDR: [&str; 5] = ["sdr", "hdr10", "hdr10plus", "hlg", "dolby_vision"];

/// `audio_codecs` ist ein JSON-Array oder eine Komma-Liste.
fn audio_list(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else { return Vec::new() };
    let list = serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_else(|_| raw.split(',').map(|s| s.to_owned()).collect());
    list.into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Medienobjekt; leere oder ungültige Felder entfallen.
fn media(m: &MediaInfo, hdr: Option<&str>) -> Value {
    let mut o = Map::new();
    o.insert(
        "audio_codecs".into(),
        json!(audio_list(m.audio_codecs.as_deref())),
    );
    let text = |v: &Option<String>| v.clone().filter(|s| !s.is_empty());
    let natural = |v: Option<i64>| v.filter(|n| *n >= 1);
    for (k, v) in [
        ("container", text(&m.container).map(Value::from)),
        ("video_codec", text(&m.video_codec).map(Value::from)),
        ("width", natural(m.width).map(Value::from)),
        ("height", natural(m.height).map(Value::from)),
        (
            "bit_depth",
            natural(m.bit_depth).filter(|n| *n <= 16).map(Value::from),
        ),
        (
            "size_bytes",
            m.size_bytes.filter(|n| *n >= 0).map(Value::from),
        ),
        ("bitrate", m.bitrate.filter(|n| *n >= 0).map(Value::from)),
        ("audio_channels", natural(m.audio_channels).map(Value::from)),
        (
            "audio_bitrate",
            m.audio_bitrate.filter(|n| *n >= 0).map(Value::from),
        ),
        (
            "video_bitrate",
            m.video_bitrate.filter(|n| *n >= 0).map(Value::from),
        ),
        ("fps", m.fps.filter(|f| *f > 0.0).map(Value::from)),
        (
            "hdr",
            hdr.filter(|h| HDR.contains(h))
                .map(|h| Value::from(h.to_owned())),
        ),
    ] {
        if let Some(v) = v {
            o.insert(k.into(), v);
        }
    }
    Value::Object(o)
}

pub fn video_get(
    conn: &Connection,
    req: &CatalogVideoGetRequestV1,
) -> Result<CatalogVideoGetResponseV1, QueryError> {
    let id = req.video_id.0.to_string();
    let v = videos::get_by_correlation(conn, &id)
        .map_err(|e| QueryError::Internal(e.to_string()))?
        .ok_or_else(|| QueryError::NotFound(format!("video {id} not found")))?;
    let mut o = Map::new();
    o.insert("video_id".into(), json!(v.correlation_id));
    o.insert("status".into(), json!(v.status.as_str()));
    o.insert("original_name".into(), json!(v.original_name));
    o.insert("origin".into(), json!(v.origin));
    o.insert("sha256_original".into(), json!(v.sha256_original));
    o.insert("source".into(), media(&v.source, v.src_hdr.as_deref()));
    if let Some(d) = v.duration_s.filter(|d| *d >= 0.0) {
        o.insert("duration_s".into(), json!(d));
    }
    if v.result.video_codec.is_some() {
        o.insert("result".into(), media(&v.result, None));
    }
    for (k, val) in [
        ("stored_path", v.stored_path),
        ("sha256_stored", v.sha256_stored),
    ] {
        if let Some(val) = val {
            o.insert(k.into(), json!(val));
        }
    }
    // A corrupt value must not make the whole query fail: omit it instead.
    if let Some(id) = v
        .status_event_id
        .filter(|id| serde_json::from_value::<Ulid>(json!(id)).is_ok())
    {
        o.insert("status_event_id".into(), json!(id));
    }
    o.insert("encode_status".into(), json!(v.encode_status.as_str()));
    if let Some(id) = v
        .encode_status_event_id
        .filter(|id| serde_json::from_value::<Ulid>(json!(id)).is_ok())
    {
        o.insert("encode_status_event_id".into(), json!(id));
    }
    if let Some(p) = v
        .encode
        .encode_profile
        .filter(|p| serde_json::from_value::<EncodeProfile>(json!(p)).is_ok())
    {
        o.insert("encode_profile".into(), json!(p));
    }
    serde_json::from_value(Value::Object(o))
        .map_err(|e| QueryError::Internal(format!("video {id}: {e}")))
}
