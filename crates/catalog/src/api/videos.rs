//! Videos (lesend): Suche, Detail, Zeitleiste, Vorschaubild.

use std::collections::HashMap;
use std::str::FromStr;

use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use super::AppState;
use super::error::ApiError;
use super::model::{envelope, normalize_rfc3339, video_summary};
use super::paging::{ApiPage, PageParams, api_page};
use super::query::QueryParams;
use crate::db::events::{self, EventFilter};
use crate::db::sort_info::SortInfo;
use crate::db::videos::{
    EncodeStatus, MediaInfo, StalledFilter, Video, VideoFilter, VideoSort, VideoStatus, is_stalled,
};
use crate::db::{DbError, Page, SortDirection, artists, duplicates, rejects, sort_info, videos};
use crate::thumbnails::{DEFAULT_WIDTH, ThumbError, WIDTHS};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/videos", get(list))
        .route("/videos/{video_id}", get(detail))
        .route("/videos/{video_id}/events", get(timeline))
        .route("/videos/{video_id}/thumbnail", get(thumbnail))
}

fn parse_bool(q: &QueryParams, key: &str) -> Result<Option<bool>, ApiError> {
    q.get(key)
        .map(|v| match v {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(ApiError::bad_request(format!(
                "`{key}` must be `true` or `false`"
            ))),
        })
        .transpose()
}

fn non_negative<T: FromStr + PartialOrd + Default>(
    q: &QueryParams,
    key: &str,
) -> Result<Option<T>, ApiError> {
    let v = q.get_parsed::<T>(key)?;
    if v.as_ref().is_some_and(|n| *n < T::default()) {
        return Err(ApiError::bad_request(format!(
            "`{key}` must not be negative"
        )));
    }
    Ok(v)
}

fn parse_sort(q: &QueryParams) -> Result<(VideoSort, SortDirection), ApiError> {
    let raw = q.get("sort").unwrap_or("-created_at");
    let (name, direction) = match raw.strip_prefix('-') {
        Some(n) => (n, SortDirection::Desc),
        None => (raw, SortDirection::Asc),
    };
    let sort = match name {
        "created_at" => VideoSort::CreatedAt,
        "updated_at" => VideoSort::UpdatedAt,
        "original_name" => VideoSort::OriginalName,
        "size_bytes" => VideoSort::SizeBytes,
        "duration_s" => VideoSort::DurationS,
        _ => return Err(ApiError::bad_request("invalid `sort`")),
    };
    Ok((sort, direction))
}

/// Filter keys of `GET /videos` (and of the `filter` object of `POST /videos/encode`).
pub(super) const FILTER_KEYS: &[&str] = &[
    "status",
    "q",
    "origin",
    "src_video_codec",
    "video_codec",
    "encode_profile",
    "encoded_on",
    "artist_id",
    "created_from",
    "created_to",
    "min_height",
    "max_height",
    "min_duration_s",
    "max_duration_s",
    "hdr",
    "has_warnings",
    "stalled",
    "include_hidden",
    "encode_status",
    "min_size_bytes",
    "max_size_bytes",
    "codec",
    "exclude_codec",
    "min_bits_per_pixel",
    "max_bits_per_pixel",
];

/// Codec names are lower-case ffprobe `codec_name`s.
fn codec_list(q: &QueryParams, key: &str) -> Result<Vec<String>, ApiError> {
    q.all(key)
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(|s| {
            let c = s.to_ascii_lowercase();
            if c.chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
            {
                Ok(c)
            } else {
                Err(ApiError::bad_request(format!("invalid codec in `{key}`")))
            }
        })
        .collect()
}

fn finite_non_negative(q: &QueryParams, key: &str) -> Result<Option<f64>, ApiError> {
    let v = non_negative::<f64>(q, key)?;
    if v.is_some_and(|n| !n.is_finite()) {
        return Err(ApiError::bad_request(format!("invalid value for `{key}`")));
    }
    Ok(v)
}

/// The encode-related filter fields only (everything else default).
pub(super) fn parse_encode_fields(q: &QueryParams) -> Result<VideoFilter, ApiError> {
    let encode_statuses = q
        .all("encode_status")
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(|s| {
            EncodeStatus::from_str(s)
                .map_err(|_| ApiError::bad_request(format!("unknown encode_status {s:?}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(VideoFilter {
        encode_statuses,
        min_size_bytes: non_negative(q, "min_size_bytes")?,
        max_size_bytes: non_negative(q, "max_size_bytes")?,
        codecs: codec_list(q, "codec")?,
        exclude_codecs: codec_list(q, "exclude_codec")?,
        min_bits_per_pixel: finite_non_negative(q, "min_bits_per_pixel")?,
        max_bits_per_pixel: finite_non_negative(q, "max_bits_per_pixel")?,
        ..VideoFilter::default()
    })
}

pub(super) fn parse_filter(q: &QueryParams, state: &AppState) -> Result<VideoFilter, ApiError> {
    let statuses = q
        .all("status")
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(|s| {
            VideoStatus::from_str(s)
                .map_err(|_| ApiError::bad_request(format!("unknown status {s:?}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let origin = match q.get("origin") {
        None => None,
        Some(o @ ("manual" | "download")) => Some(o.to_owned()),
        Some(_) => {
            return Err(ApiError::bad_request(
                "`origin` must be `manual` or `download`",
            ));
        }
    };
    let text = |k: &str| q.get(k).filter(|s| !s.is_empty()).map(str::to_owned);
    let (sort, direction) = parse_sort(q)?;
    let duration = |k| -> Result<Option<f64>, ApiError> {
        Ok(non_negative::<f64>(q, k)?.filter(|d| d.is_finite()))
    };
    Ok(VideoFilter {
        statuses,
        include_hidden: parse_bool(q, "include_hidden")?.unwrap_or(false),
        text: text("q"),
        origin,
        src_video_codec: text("src_video_codec"),
        video_codec: text("video_codec"),
        encode_profile: text("encode_profile"),
        encoded_on: text("encoded_on"),
        artist_id: q.get_parsed("artist_id")?,
        created_from: q.get("created_from").map(normalize_rfc3339).transpose()?,
        created_to: q.get("created_to").map(normalize_rfc3339).transpose()?,
        min_height: non_negative(q, "min_height")?,
        max_height: non_negative(q, "max_height")?,
        min_duration_s: duration("min_duration_s")?,
        max_duration_s: duration("max_duration_s")?,
        hdr: parse_bool(q, "hdr")?,
        has_warnings: parse_bool(q, "has_warnings")?,
        stalled: parse_bool(q, "stalled")?.map(|want| StalledFilter {
            want,
            now: Utc::now(),
            policy: (*state.stuck_policy.get()).clone(),
        }),
        sha256: None,
        sort,
        direction,
        ..parse_encode_fields(q)?
    })
}

fn parse_video_id(raw: &str) -> Result<i64, ApiError> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id >= 1)
        .ok_or_else(|| ApiError::bad_request("invalid video id"))
}

/// Zeile der Videoliste samt aufgelöster Künstlerdaten.
struct Row {
    video: Video,
    sort: Option<SortInfo>,
    artist: Option<(i64, String)>,
    stalled: bool,
}

pub(super) fn artist_ref(
    conn: &Connection,
    cache: &mut HashMap<i64, Option<(i64, String)>>,
    id: Option<i64>,
) -> Result<Option<(i64, String)>, DbError> {
    let Some(id) = id else { return Ok(None) };
    if let Some(hit) = cache.get(&id) {
        return Ok(hit.clone());
    }
    let found = artists::get(conn, id)?.map(|a| (a.id, a.name));
    cache.insert(id, found.clone());
    Ok(found)
}

fn artist_json(a: &Option<(i64, String)>) -> Value {
    a.as_ref()
        .map_or(Value::Null, |(id, name)| json!({ "id": id, "name": name }))
}

/// `VideoSummary` (OpenAPI).
fn summary(row: &Row) -> Value {
    video_summary(
        &row.video,
        Some(row.stalled),
        row.sort.as_ref().map(|s| s.title.as_str()),
        row.artist.as_ref(),
    )
}

async fn list(
    State(state): State<AppState>,
    q: QueryParams,
) -> Result<Json<ApiPage<Value>>, ApiError> {
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let filter = parse_filter(&q, &state)?;
    let policy = filter.stalled.as_ref().map(|s| s.policy.clone());
    let policy = policy.unwrap_or_else(|| (*state.stuck_policy.get()).clone());
    let found = state
        .readers
        .read(move |conn| {
            let found = videos::list(conn, &filter, page)?;
            let now = Utc::now();
            let mut cache = HashMap::new();
            let mut items = Vec::with_capacity(found.items.len());
            for video in found.items {
                let sort = sort_info::get(conn, video.id)?;
                let artist = artist_ref(conn, &mut cache, sort.as_ref().and_then(|s| s.artist_id))?;
                let stalled = is_stalled(conn, &video, now, &policy)?;
                items.push(Row {
                    video,
                    sort,
                    artist,
                    stalled,
                });
            }
            Ok(Page {
                items,
                total: found.total,
                limit: found.limit,
                offset: found.offset,
            })
        })
        .await?;
    Ok(Json(api_page(found, |r| Ok(summary(&r)))?))
}

fn audio_list(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else { return Vec::new() };
    if let Ok(list) = serde_json::from_str::<Vec<String>>(raw) {
        return list;
    }
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// API-`ProbeInfo` aus Medienfeldern.
pub(super) fn probe_info(m: &MediaInfo, hdr: Option<&str>, duration_s: Option<f64>) -> Value {
    json!({
        "container": m.container,
        "video_codec": m.video_codec,
        "audio_codecs": audio_list(m.audio_codecs.as_deref()),
        "size_bytes": m.size_bytes,
        "bitrate": m.bitrate,
        "width": m.width,
        "height": m.height,
        "fps": m.fps,
        "bit_depth": m.bit_depth,
        "audio_channels": m.audio_channels,
        "audio_bitrate": m.audio_bitrate,
        "video_bitrate": m.video_bitrate,
        "hdr": hdr,
        "duration_s": duration_s,
    })
}

/// Warnungen aus `videos.warnings` im API-Format (`code` und `message` Pflicht).
fn map_warnings(raw: Option<&str>) -> Vec<Value> {
    let Some(Value::Array(list)) = raw.and_then(|r| serde_json::from_str(r).ok()) else {
        return Vec::new();
    };
    list.into_iter()
        .map(|w| {
            let Value::Object(mut m) = w else {
                return json!({ "code": "UNKNOWN", "message": w.to_string() });
            };
            if m.get("code").is_some_and(Value::is_string)
                && m.get("message").is_some_and(Value::is_string)
            {
                return Value::Object(m);
            }
            let kind = m.get("kind").and_then(Value::as_str).unwrap_or("unknown");
            let field = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("?").to_owned();
            let (code, message) = if kind == "invalid_transition" {
                (
                    "INVALID_TRANSITION".to_owned(),
                    format!(
                        "Ungültiger Übergang {} → {} durch Event {}",
                        field("from"),
                        field("to"),
                        field("type")
                    ),
                )
            } else {
                (kind.to_uppercase(), format!("Warnung {kind}"))
            };
            m.insert("code".into(), Value::String(code));
            m.insert("message".into(), Value::String(message));
            Value::Object(m)
        })
        .collect()
}

/// Alles, was `VideoDetail` über das Video hinaus braucht.
struct DetailData {
    video: Video,
    sort: Option<SortInfo>,
    artist: Option<(i64, String)>,
    suggested: Option<(i64, String)>,
    ingested: Option<Value>,
    last_event_time: Option<String>,
    replaces: Option<i64>,
    open_duplicate_id: Option<i64>,
    open_reject_id: Option<i64>,
    stalled: bool,
}

fn load_detail(
    conn: &Connection,
    id: i64,
    policy: &crate::db::videos::StuckPolicy,
) -> Result<Option<DetailData>, DbError> {
    let Some(video) = videos::get(conn, id)? else {
        return Ok(None);
    };
    let timeline = events::timeline(conn, &video.correlation_id)?;
    let ingested = timeline
        .iter()
        .find(|e| e.r#type == "video.ingested")
        .and_then(|e| serde_json::from_str::<Value>(&e.data).ok());
    let last_event_time = timeline.iter().map(|e| e.time.clone()).max();
    let sort = sort_info::get(conn, id)?;
    let mut cache = HashMap::new();
    let artist = artist_ref(conn, &mut cache, sort.as_ref().and_then(|s| s.artist_id))?;
    let suggested = artist_ref(
        conn,
        &mut cache,
        sort.as_ref().and_then(|s| s.suggested_artist_id),
    )?;
    let open_duplicate_id = duplicates::for_video(conn, id)?
        .into_iter()
        .find(|d| d.status == duplicates::DuplicateStatus::Open)
        .map(|d| d.id);
    let open_reject_id = rejects::list(
        conn,
        &rejects::RejectFilter {
            resolved: rejects::ResolvedFilter::Open,
            video_id: Some(id),
            ..Default::default()
        },
        crate::db::PageRequest::new(1, 0),
    )?
    .items
    .first()
    .map(|r| r.id);
    let stalled = is_stalled(conn, &video, Utc::now(), policy)?;
    Ok(Some(DetailData {
        replaces: videos::replaced_by_target(conn, id)?,
        video,
        sort,
        artist,
        suggested,
        ingested,
        last_event_time,
        open_duplicate_id,
        open_reject_id,
        stalled,
    }))
}

/// `VideoDetail` (OpenAPI).
fn detail_json(d: &DetailData) -> Value {
    let v = &d.video;
    let mut m = Map::new();
    let mut put = |k: &str, val: Value| {
        m.insert(k.into(), val);
    };
    put("id", json!(v.id));
    put("correlation_id", json!(v.correlation_id));
    put("original_name", json!(v.original_name));
    put("origin", json!(v.origin));
    put("origin_ref", json!(v.origin_ref));
    put("status", json!(v.status.as_str()));
    put("encode_status", json!(v.encode_status.as_str()));
    put("encode_detail", json!(v.encode_detail));
    put("stalled", json!(d.stalled));
    // Näherung: es gibt keine Statusspalte mit Zeit, das jüngste Event ist der letzte Übergang.
    put(
        "status_since",
        json!(d.last_event_time.as_deref().unwrap_or(&v.updated_at)),
    );
    put("stored_path", json!(v.stored_path));
    put(
        "inbox_relpath",
        d.ingested
            .as_ref()
            .and_then(|i| i.get("inbox_relpath").cloned())
            .unwrap_or(Value::Null),
    );
    put("replaced_by", json!(v.replaced_by));
    put("replaces", json!(d.replaces));
    put("sha256_original", json!(v.sha256_original));
    put("sha256_stored", json!(v.sha256_stored));
    put(
        "source",
        probe_info(&v.source, v.src_hdr.as_deref(), v.duration_s),
    );
    put(
        "result",
        if v.result.video_codec.is_some() {
            probe_info(&v.result, None, v.duration_s)
        } else {
            Value::Null
        },
    );
    put("encode", encode_json(v));
    put(
        "sort",
        d.sort.as_ref().map_or(Value::Null, |s| {
            json!({
                "title": s.title,
                "rule": s.rule,
                "artist": artist_json(&d.artist),
                "suggested_artist": artist_json(&d.suggested),
            })
        }),
    );
    put(
        "warnings",
        Value::Array(map_warnings(v.warnings.as_deref())),
    );
    put("open_duplicate_id", json!(d.open_duplicate_id));
    put("open_reject_id", json!(d.open_reject_id));
    put("created_at", json!(v.created_at));
    put("updated_at", json!(v.updated_at));
    Value::Object(m)
}

fn encode_json(v: &Video) -> Value {
    let e = &v.encode;
    let Some(profile) = &e.encode_profile else {
        return Value::Null;
    };
    let mut m = Map::new();
    m.insert("profile".into(), json!(profile));
    if let Some(s) = e
        .encode_settings
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(Value::is_object)
    {
        m.insert("settings".into(), s);
    }
    if let Some(h) = &e.encoded_on {
        m.insert("encoded_on".into(), json!(h));
    }
    if let Some(s) = e.encode_seconds {
        m.insert("encode_seconds".into(), json!(s));
    }
    Value::Object(m)
}

async fn detail(
    State(state): State<AppState>,
    Path(video_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = parse_video_id(&video_id)?;
    let policy = state.stuck_policy.get();
    let data = state
        .readers
        .read(move |conn| load_detail(conn, id, &policy))
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(detail_json(&data)))
}

async fn timeline(
    State(state): State<AppState>,
    Path(video_id): Path<String>,
    q: QueryParams,
) -> Result<Json<ApiPage<Value>>, ApiError> {
    let id = parse_video_id(&video_id)?;
    let page = PageParams::from_query(&q)?.to_page_request()?;
    let found = state
        .readers
        .read(move |conn| {
            let Some(v) = videos::get(conn, id)? else {
                return Ok(None);
            };
            let filter = EventFilter {
                correlation_id: Some(v.correlation_id),
                direction: SortDirection::Asc,
                ..Default::default()
            };
            events::list(conn, &filter, page).map(Some)
        })
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(api_page(found, envelope)?))
}

async fn thumbnail(
    State(state): State<AppState>,
    Path(video_id): Path<String>,
    q: QueryParams,
) -> Result<Response, ApiError> {
    let id = parse_video_id(&video_id)?;
    let t = non_negative::<f64>(&q, "t")?;
    if t.is_some_and(|t| !t.is_finite()) {
        return Err(ApiError::bad_request("invalid `t`"));
    }
    let width = q.get_parsed::<u32>("width")?.unwrap_or(DEFAULT_WIDTH);
    if !WIDTHS.contains(&width) {
        return Err(ApiError::bad_request("`width` must be 160, 320 or 640"));
    }
    let (video, ingested_path) = state
        .readers
        .read(move |conn| {
            let Some(v) = videos::get(conn, id)? else {
                return Ok(None);
            };
            let path = if v.stored_path.is_none() {
                events::timeline(conn, &v.correlation_id)?
                    .into_iter()
                    .find(|e| e.r#type == "video.ingested")
                    .and_then(|e| serde_json::from_str::<Value>(&e.data).ok())
                    .and_then(|d| d["path"].as_str().map(str::to_owned))
            } else {
                None
            };
            Ok(Some((v, path)))
        })
        .await?
        .ok_or(ApiError::NotFound)?;
    let jpeg = state
        .thumbnails
        .get(&video, ingested_path.as_deref(), t, width)
        .await
        .map_err(|e| match e {
            ThumbError::NotAvailable => ApiError::NotFoundDetail("Datei nicht verfügbar".into()),
            ThumbError::Timeout => ApiError::Unavailable { retry_after_s: 30 },
            other => ApiError::Internal(other.to_string()),
        })?;
    let mut resp = jpeg.into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_pass_through_and_map_invalid_transition() {
        let raw = r#"[{"code":"SUBS","message":"dropped"},
            {"kind":"invalid_transition","from":"STORED","to":"ENCODING","type":"encode.started","event_id":"x"},
            {"kind":"other"}, "text"]"#;
        let w = map_warnings(Some(raw));
        assert_eq!(w[0]["code"], "SUBS");
        assert_eq!(w[1]["code"], "INVALID_TRANSITION");
        assert!(w[1]["message"].as_str().unwrap().contains("STORED"));
        assert_eq!(w[1]["event_id"], "x", "extra fields are kept");
        assert_eq!(w[2]["code"], "OTHER");
        assert_eq!(w[3]["code"], "UNKNOWN");
        assert!(map_warnings(None).is_empty());
        assert!(map_warnings(Some("not json")).is_empty());
    }

    #[test]
    fn audio_codecs_accept_json_and_commas() {
        assert_eq!(audio_list(Some(r#"["aac","opus"]"#)), ["aac", "opus"]);
        assert_eq!(audio_list(Some("aac, opus")), ["aac", "opus"]);
        assert!(audio_list(None).is_empty());
    }

    #[test]
    fn sort_parsing() {
        let q = |s: &str| QueryParams::parse(s);
        assert_eq!(
            parse_sort(&q("")).unwrap(),
            (VideoSort::CreatedAt, SortDirection::Desc)
        );
        assert_eq!(
            parse_sort(&q("sort=original_name")).unwrap(),
            (VideoSort::OriginalName, SortDirection::Asc)
        );
        assert!(parse_sort(&q("sort=nope")).is_err());
    }
}
