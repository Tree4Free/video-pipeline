//! Dashboard: `GET /dashboard`.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};

use super::AppState;
use super::error::ApiError;
use super::query::QueryParams;
use crate::db::{dashboard, videos};
use crate::progress::ProgressSource;

pub fn routes() -> Router<AppState> {
    Router::new().route("/dashboard", get(get_dashboard))
}

/// Fenster (`1h|24h|7d|30d`) → Länge in Stunden.
fn window_hours(window: &str) -> Option<u32> {
    match window {
        "1h" => Some(1),
        "24h" => Some(24),
        "7d" => Some(7 * 24),
        "30d" => Some(30 * 24),
        _ => None,
    }
}

async fn get_dashboard(
    State(state): State<AppState>,
    q: QueryParams,
) -> Result<Json<Value>, ApiError> {
    let window = q.get("window").unwrap_or("24h").to_owned();
    let hours = window_hours(&window)
        .ok_or_else(|| ApiError::bad_request("`window` must be one of 1h, 24h, 7d, 30d"))?;
    let now = Utc::now();
    let from =
        (now - Duration::hours(i64::from(hours))).to_rfc3339_opts(SecondsFormat::Millis, true);
    let policy = state.stuck_policy.get();
    let active = state.progress.active();

    let (queues, encode_queues, tp, saved, error_rate, stalled, (dups, rejects, unsorted)) = state
        .readers
        .read(move |conn| {
            Ok((
                dashboard::queues(conn)?,
                dashboard::encode_queues(conn)?,
                dashboard::throughput(conn, &from)?,
                dashboard::storage_saved_bytes(conn)?,
                dashboard::error_rate(conn, &from)?,
                videos::count_stalled(conn, now, &policy)?,
                dashboard::open_counts(conn)?,
            ))
        })
        .await?;

    let queues: Vec<Value> = queues
        .into_iter()
        .map(|(status, count, oldest)| {
            json!({ "status": status.as_str(), "count": count, "oldest_since": oldest })
        })
        .collect();
    let encode_queues: Vec<Value> = encode_queues
        .into_iter()
        .map(|(status, count, oldest)| {
            json!({ "encode_status": status.as_str(), "count": count, "oldest_since": oldest })
        })
        .collect();
    let active = serde_json::to_value(active).map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(json!({
        "generated_at": now.to_rfc3339_opts(SecondsFormat::Millis, true),
        "window": window,
        "queues": queues,
        "encode_queues": encode_queues,
        "active_encodes": active,
        "throughput": {
            "videos_stored": tp.videos_stored,
            "bytes_in": tp.bytes_in,
            "seconds_encoded": tp.seconds_encoded,
            "videos_per_hour": tp.videos_stored as f64 / f64::from(hours),
        },
        "storage_saved_bytes": saved,
        "error_rate": error_rate,
        "stalled_count": stalled,
        "open_duplicates": dups,
        "open_rejects": rejects,
        "unsorted_count": unsorted,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows() {
        assert_eq!(window_hours("1h"), Some(1));
        assert_eq!(window_hours("30d"), Some(720));
        assert_eq!(window_hours("2h"), None);
    }
}
