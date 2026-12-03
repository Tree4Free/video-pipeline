//! Application logs: `GET /logs` (lesend, Keyset-Cursor, Design-Doc 9).
//!
//! Anders als die übrigen Listen kein Offset-Paging und kein `total`: Logs wachsen und werden
//! laufend aufgeräumt, Offsets würden zwischen zwei Seiten verrutschen, und ein `COUNT(*)` über
//! hunderttausende Zeilen je Seite wäre unnötig teuer.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::DateTime;
use serde::Serialize;

use super::AppState;
use super::error::ApiError;
use super::model::normalize_rfc3339;
use super::query::QueryParams;
use crate::db::logs::{self, LogCursor, LogFilter, LogLevel, StoredLog};
use crate::db::videos;

pub const DEFAULT_LIMIT: u32 = 100;
pub const MAX_LIMIT: u32 = 500;

pub fn routes() -> Router<AppState> {
    Router::new().route("/logs", get(search))
}

/// Antwort von `GET /logs`.
#[derive(Debug, Serialize)]
pub struct LogPage {
    pub items: Vec<StoredLog>,
    pub next_cursor: Option<String>,
}

pub fn encode_cursor(c: &LogCursor) -> String {
    URL_SAFE_NO_PAD.encode(format!("k:{}|{}", c.ts, c.id))
}

pub fn decode_cursor(cursor: &str) -> Result<LogCursor, ApiError> {
    let invalid = || ApiError::bad_request("invalid `cursor`");
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
    let text = String::from_utf8(bytes).map_err(|_| invalid())?;
    let (ts, id) = text
        .strip_prefix("k:")
        .and_then(|r| r.split_once('|'))
        .ok_or_else(invalid)?;
    DateTime::parse_from_rfc3339(ts).map_err(|_| invalid())?;
    Ok(LogCursor {
        ts: ts.to_owned(),
        id: id.parse().map_err(|_| invalid())?,
    })
}

/// Query → Filter. `video_id` bleibt getrennt, weil es erst in der DB aufgelöst wird.
fn parse_filter(q: &QueryParams) -> Result<(LogFilter, Option<i64>), ApiError> {
    let mut f = LogFilter {
        services: q
            .all("service")
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        instance: q.get("instance").map(str::to_owned),
        ..LogFilter::default()
    };
    if let Some(l) = q.get("level") {
        f.level = Some(LogLevel::parse(l).ok_or_else(|| {
            ApiError::bad_request("`level` must be one of error, warn, info, debug, trace")
        })?);
    }
    f.from = q.get("from").map(normalize_rfc3339).transpose()?;
    f.to = q.get("to").map(normalize_rfc3339).transpose()?;
    f.text = q.get("q").filter(|s| !s.is_empty()).map(str::to_owned);
    if let Some(c) = q.get("correlation_id") {
        let ulid = c
            .parse::<ulid::Ulid>()
            .map_err(|_| ApiError::bad_request("invalid `correlation_id`"))?;
        f.video_ulid = Some(ulid.to_string());
    }
    Ok((f, q.get_parsed::<i64>("video_id")?))
}

async fn search(State(state): State<AppState>, q: QueryParams) -> Result<Json<LogPage>, ApiError> {
    let limit = q.get_parsed::<u32>("limit")?.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "`limit` must be between 1 and {MAX_LIMIT}"
        )));
    }
    let after = q.get("cursor").map(decode_cursor).transpose()?;
    let (filter, video_id) = parse_filter(&q)?;
    let slice = state
        .readers
        .read(move |conn| {
            let mut f = filter;
            if let Some(id) = video_id {
                // Unbekanntes Video oder widersprüchliche correlation_id → leeres Ergebnis.
                let Some(v) = videos::get(conn, id)? else {
                    return Ok(None);
                };
                if f.video_ulid
                    .as_ref()
                    .is_some_and(|c| *c != v.correlation_id)
                {
                    return Ok(None);
                }
                f.video_ulid = Some(v.correlation_id);
            }
            logs::list(conn, &f, after.as_ref(), limit).map(Some)
        })
        .await?;
    Ok(Json(match slice {
        Some(s) => LogPage {
            items: s.items,
            next_cursor: s.next.as_ref().map(encode_cursor),
        },
        None => LogPage {
            items: Vec::new(),
            next_cursor: None,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_roundtrip_and_rejection() {
        let c = LogCursor {
            ts: "2026-01-01T00:00:00.000Z".into(),
            id: 42,
        };
        assert_eq!(decode_cursor(&encode_cursor(&c)).unwrap(), c);
        for bad in [
            "!!!",
            &URL_SAFE_NO_PAD.encode("o:5"),
            &URL_SAFE_NO_PAD.encode("k:nope|1"),
            &URL_SAFE_NO_PAD.encode("k:2026-01-01T00:00:00.000Z|x"),
            &URL_SAFE_NO_PAD.encode("k:2026-01-01T00:00:00.000Z"),
        ] {
            assert!(decode_cursor(bad).is_err(), "{bad}");
        }
    }
}
