//! Hash workers: the built-in one and remote ones, with their weight, concurrency and tokens.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use vp_catalog::hash_runs::{self, RunStats, WorkerStats};
use vp_catalog::hash_workers::{self, HashWorker};
use vp_hasher::tokens;

use super::{Layout, Notice, back, render};
use crate::{WebError, WebState};

#[derive(Debug)]
pub struct WorkerView {
    pub w: HashWorker,
    /// How the connected session reads files, or "" when not connected.
    pub connected: String,
    /// Worker program, hasher and platform from the last handshake.
    pub software: String,
    /// Throughput of the last day and week; empty without finished jobs.
    pub last_day: String,
    pub last_week: String,
    /// Last week by parallel jobs: (parallel jobs, summary). Shown when there is more than
    /// one setting to compare.
    pub by_parallel: Vec<(i64, String)>,
}

/// One line like "12 videos · 34.5 videos/h while busy · 1 min 12 s per video".
fn summary(s: &RunStats) -> String {
    if s.ok == 0 && s.failed == 0 {
        return String::new();
    }
    let mut parts = vec![format!(
        "{} video{}",
        s.ok,
        if s.ok == 1 { "" } else { "s" }
    )];
    if let Some(v) = s.videos_per_hour {
        parts.push(format!("{v:.1} videos/h while busy"));
    }
    if let Some(a) = s.avg_seconds {
        parts.push(format!("{} per video", duration(a)));
    }
    if let Some(r) = s.realtime_factor {
        parts.push(format!("{r:.1}× real time"));
    }
    if let Some(m) = s.mb_per_s {
        parts.push(format!("{m:.1} MB/s"));
    }
    if s.failed > 0 {
        parts.push(format!("{} failed", s.failed));
    }
    parts.join(" · ")
}

fn duration(seconds: f64) -> String {
    let s = seconds.round() as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

#[derive(Template)]
#[template(path = "workers.html")]
pub struct ListPage {
    pub layout: Layout,
    pub workers: Vec<WorkerView>,
    /// A new token, shown once after it was created.
    pub token: Option<(String, String)>,
    pub profile: String,
}

fn software(info: Option<&serde_json::Value>) -> String {
    let Some(info) = info else {
        return String::new();
    };
    let s = |a: &str, b: &str| info[a][b].as_str().unwrap_or_default().to_owned();
    let mut parts = vec![format!("worker {}", s("worker", "version"))];
    parts.push(format!(
        "{} {}",
        s("hasher", "implementation"),
        s("hasher", "version")
    ));
    let platform = s("worker", "platform");
    if !platform.is_empty() {
        parts.push(platform);
    }
    parts.join(" · ")
}

async fn page(
    state: &WebState,
    notice: Option<String>,
    token: Option<(String, String)>,
) -> Result<Response, WebError> {
    let layout = Layout::new(state, "/workers", notice).await?;
    let list = state
        .db
        .call(|c| {
            hash_workers::ensure_local(c, vp_hasher::local::DEFAULT_CONCURRENCY)?;
            hash_workers::list(c)
        })
        .await?;
    let mut stats = state.db.call(|c| hash_runs::current(c)).await?;
    let connected = state.worker_api.connected_workers();
    let settings = state.hasher.settings().await?;
    let workers = list
        .into_iter()
        .map(|w| {
            let connected = if w.is_local {
                if w.enabled { "built in" } else { "" }.to_owned()
            } else {
                connected
                    .iter()
                    .find(|(id, _)| *id == w.id)
                    .map(|(_, access)| {
                        serde_json::to_value(access)
                            .ok()
                            .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
                            .unwrap_or_default()
                    })
                    .unwrap_or_default()
            };
            let st: WorkerStats = stats.remove(&w.id).unwrap_or_default();
            WorkerView {
                last_day: summary(&st.last_day),
                last_week: summary(&st.last_week),
                by_parallel: if st.by_parallel.len() > 1 {
                    st.by_parallel
                        .iter()
                        .map(|(p, s)| (*p, summary(s)))
                        .collect()
                } else {
                    Vec::new()
                },
                software: if w.is_local {
                    String::new()
                } else {
                    software(w.info.as_ref())
                },
                connected,
                w,
            }
        })
        .collect();
    render(&ListPage {
        layout,
        workers,
        token,
        profile: settings.profile.id(),
    })
}

pub async fn list(
    State(state): State<WebState>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    page(&state, n.msg, None).await
}

#[derive(Debug, Deserialize)]
pub struct AddForm {
    pub id: String,
}

/// Weight of a worker added on this page; remote machines are preferred over the built-in
/// worker (50) until changed.
const NEW_WORKER_WEIGHT: i64 = 80;

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub async fn add(
    State(state): State<WebState>,
    Form(form): Form<AddForm>,
) -> Result<Response, WebError> {
    let id = form.id.trim().to_owned();
    if !valid_id(&id) {
        return Err(WebError::BadRequest(
            "the id may only use letters, digits, - and _".into(),
        ));
    }
    let token = tokens::generate();
    let hash = tokens::hash(&token);
    let worker_id = id.clone();
    state
        .db
        .call(move |c| hash_workers::insert_pending(c, &worker_id, &hash, NEW_WORKER_WEIGHT))
        .await?;
    tracing::info!(worker = %id, "remote hash worker added in the web UI");
    page(
        &state,
        Some(format!("Worker {id} added.")),
        Some((id, token)),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct UpdateForm {
    pub enabled: Option<bool>,
    pub weight: Option<i64>,
    pub max_concurrent: Option<i64>,
    pub name: Option<String>,
}

pub async fn update(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Form(form): Form<UpdateForm>,
) -> Result<Response, WebError> {
    let worker_id = id.clone();
    let w = state
        .db
        .call(move |c| {
            hash_workers::update_settings(
                c,
                &worker_id,
                form.enabled,
                form.weight,
                form.max_concurrent,
                form.name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty()),
            )
        })
        .await?;
    // Ends the workers' long polls, so a connected worker hears about the change now.
    state.hasher.dispatcher.wake();
    Ok(back(
        "/workers",
        &format!(
            "{}: {}, weight {}, up to {} job(s).",
            w.name,
            if w.enabled { "enabled" } else { "disabled" },
            w.weight,
            w.max_concurrent
        ),
    ))
}

pub async fn token(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Response, WebError> {
    let token = tokens::generate();
    let hash = tokens::hash(&token);
    let worker_id = id.clone();
    state
        .db
        .call(move |c| hash_workers::set_token_hash(c, &worker_id, &hash))
        .await?;
    tracing::info!(worker = %id, "hash worker token replaced in the web UI");
    page(
        &state,
        Some(format!("New token for {id}. The old one no longer works.")),
        Some((id, token)),
    )
    .await
}

pub async fn remove(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Response, WebError> {
    let worker_id = id.clone();
    state
        .db
        .call(move |c| hash_workers::remove(c, &worker_id))
        .await?;
    state.hasher.dispatcher.forget(&id);
    tracing::info!(worker = %id, "hash worker removed in the web UI");
    Ok(back("/workers", &format!("Worker {id} removed.")))
}
