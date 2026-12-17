//! Dashboard: counts, queue, workers and the live event feed.

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use vp_catalog::{events, hash_workers, jobs, videos};

use super::{Layout, Notice, render};
use crate::present::EventLine;
use crate::{WebError, WebState};

#[derive(Debug)]
pub struct Count {
    pub label: String,
    pub value: i64,
}

#[derive(Debug)]
pub struct QueueRow {
    pub kind: String,
    pub queued: i64,
    pub running: i64,
    pub failed: i64,
}

#[derive(Debug)]
pub struct WorkerRow {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub weight: i64,
    pub connected: bool,
}

#[derive(Template)]
#[template(path = "dashboard.html")]
pub struct Page {
    pub layout: Layout,
    pub statuses: Vec<Count>,
    pub queue: Vec<QueueRow>,
    pub workers: Vec<WorkerRow>,
    pub index: String,
    pub events: Vec<EventLine>,
}

pub async fn page(
    State(state): State<WebState>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/", n.msg).await?;
    let (statuses, counts, workers, recent) = state
        .db
        .call(|c| {
            Ok((
                videos::count_by_status(c)?,
                jobs::counts(c)?,
                hash_workers::list(c)?,
                events::recent(c, 30)?,
            ))
        })
        .await?;
    let mut queue: Vec<QueueRow> = Vec::new();
    for (kind, st, n) in counts {
        let k = kind.as_str().to_owned();
        let row = match queue.iter_mut().find(|r| r.kind == k) {
            Some(r) => r,
            None => {
                queue.push(QueueRow {
                    kind: k,
                    queued: 0,
                    running: 0,
                    failed: 0,
                });
                queue.last_mut().expect("pushed")
            }
        };
        match st.as_str() {
            "queued" => row.queued += n,
            "running" => row.running += n,
            "failed" => row.failed += n,
            _ => {}
        }
    }
    let connected: Vec<String> = state
        .worker_api
        .connected_workers()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let index = match state.matcher.stats() {
        Some(s) => format!(
            "{} videos, {} frames, about {} MB",
            s.videos,
            s.frames,
            s.memory_bytes / (1 << 20)
        ),
        None => "building…".to_owned(),
    };
    render(&Page {
        layout,
        statuses: statuses
            .into_iter()
            .map(|(s, n)| Count {
                label: s.as_str().to_owned(),
                value: n,
            })
            .collect(),
        queue,
        workers: workers
            .into_iter()
            .map(|w| WorkerRow {
                connected: w.is_local || connected.contains(&w.id),
                id: w.id,
                name: w.name,
                enabled: w.enabled,
                weight: w.weight,
            })
            .collect(),
        index,
        events: recent.iter().map(EventLine::new).collect(),
    })
}
