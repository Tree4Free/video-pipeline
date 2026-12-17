//! Rejected files: send them back through the inbox or move them to the trash.

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use vp_catalog::files::{self, Reject};
use vp_core::VideoId;
use vp_core::events::EventKind;

use super::{Layout, Notice, back, render};
use crate::{WebError, WebState};

#[derive(Template)]
#[template(path = "rejects.html")]
pub struct ListPage {
    pub layout: Layout,
    pub rejects: Vec<Reject>,
}

pub async fn list(
    State(state): State<WebState>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/rejects", n.msg).await?;
    let rejects = state.db.call(|c| files::open_rejects(c)).await?;
    render(&ListPage { layout, rejects })
}

pub async fn retry(
    State(state): State<WebState>,
    Path(id): Path<i64>,
) -> Result<Response, WebError> {
    let storage = state.storage.clone();
    let target = state
        .db
        .call(move |c| Ok(files::retry_reject(c, &storage, VideoId(id))))
        .await??;
    Ok(back(
        "/rejects",
        &format!("Moved back to {target}; it is ingested again on the next inbox scan."),
    ))
}

pub async fn trash(
    State(state): State<WebState>,
    Path(id): Path<i64>,
) -> Result<Response, WebError> {
    let storage = state.storage.clone();
    let target = state
        .db
        .call(move |c| Ok(files::trash_reject(c, &storage, VideoId(id))))
        .await??;
    state.bus.publish(
        Some(VideoId(id)),
        EventKind::VideoTrashed {
            path: target.clone(),
        },
    );
    Ok(back("/rejects", &format!("Moved to {target}.")))
}
