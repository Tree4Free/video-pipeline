//! The trash: files the pipeline set aside. Purging deletes them for good, and only on an
//! explicit request from here.

use askama::Template;
use axum::Form;
use axum::extract::{Query, State};
use axum::response::Response;
use serde::Deserialize;
use vp_catalog::files::{self, TrashEntry};

use super::{Layout, Notice, back, render};
use crate::present;
use crate::{WebError, WebState};

#[derive(Debug)]
pub struct Line {
    pub entry: TrashEntry,
    pub size: String,
}

#[derive(Template)]
#[template(path = "trash.html")]
pub struct ListPage {
    pub layout: Layout,
    pub lines: Vec<Line>,
    pub total: String,
}

pub async fn list(
    State(state): State<WebState>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/trash", n.msg).await?;
    let entries = state.db.call(|c| files::trash_entries(c)).await?;
    let total = present::size(entries.iter().filter_map(|e| e.size_bytes).sum());
    let lines = entries
        .into_iter()
        .map(|entry| Line {
            size: entry.size_bytes.map(present::size).unwrap_or_default(),
            entry,
        })
        .collect();
    render(&ListPage {
        layout,
        lines,
        total,
    })
}

#[derive(Debug, Deserialize)]
pub struct PurgeForm {
    /// One entry, or every entry when missing.
    pub id: Option<i64>,
    /// Must be `yes`: purging cannot be undone.
    pub confirm: Option<String>,
}

pub async fn purge(
    State(state): State<WebState>,
    Form(form): Form<PurgeForm>,
) -> Result<Response, WebError> {
    if form.confirm.as_deref() != Some("yes") {
        return Ok(back(
            "/trash",
            "Nothing deleted: tick the confirmation first.",
        ));
    }
    let storage = state.storage.clone();
    let ids = form.id.map(|id| vec![id]);
    let purged = state
        .db
        .call(move |c| Ok(files::purge_trash(c, &storage, ids.as_deref())))
        .await??;
    tracing::info!(
        files = purged.files,
        videos = purged.videos,
        "trash purged from the web UI"
    );
    let mut msg = format!("{} file(s) deleted for good.", purged.files);
    if purged.videos > 0 {
        msg.push_str(&format!(
            " {} video(s) removed from the catalog.",
            purged.videos
        ));
    }
    Ok(back("/trash", &msg))
}
