//! Videos that wait for a duplicate decision.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use vp_analyzer::decisions::Decision;
use vp_catalog::duplicates;
use vp_catalog::videos::{self, VideoFilter, VideoStatus};
use vp_core::VideoId;

use super::videos::{Row, rows};
use super::{Layout, Notice, back, render};
use crate::{WebError, WebState};

/// One match of a waiting video.
#[derive(Debug)]
pub struct MatchView {
    pub existing: Row,
    pub match_type: String,
    pub query_pct: String,
    pub target_pct: String,
}

/// A waiting video with its matches.
#[derive(Debug)]
pub struct Case {
    pub video: Row,
    pub matches: Vec<MatchView>,
    /// "better", "worse" or "" when not compared yet.
    pub verdict: &'static str,
}

#[derive(Template)]
#[template(path = "duplicates.html")]
pub struct ListPage {
    pub layout: Layout,
    pub cases: Vec<Case>,
}

fn pct(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.0} %")).unwrap_or_default()
}

pub async fn list(
    State(state): State<WebState>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/duplicates", n.msg).await?;
    let filter = VideoFilter {
        status: Some(VideoStatus::Duplicate),
        limit: 200,
        ..VideoFilter::default()
    };
    let (waiting, open) = state
        .db
        .call(move |c| Ok((videos::list(c, &filter)?, duplicates::list_open(c)?)))
        .await?;
    let mut cases = Vec::new();
    for video in waiting {
        let own: Vec<_> = open.iter().filter(|d| d.video_id == video.id).collect();
        let ids: Vec<VideoId> = own.iter().map(|d| d.existing_id).collect();
        let existing = state
            .db
            .call(move |c| {
                ids.iter()
                    .map(|id| videos::get(c, *id))
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;
        let existing = rows(&state, existing).await?;
        let verdict = match own.iter().find_map(|d| d.new_is_better) {
            Some(true) => "better",
            Some(false) => "worse",
            None => "",
        };
        let matches = own
            .iter()
            .zip(existing)
            .map(|(d, existing)| MatchView {
                existing,
                match_type: duplicates::match_type_str(d.match_type).to_owned(),
                query_pct: pct(d.query_match_pct),
                target_pct: pct(d.target_match_pct),
            })
            .collect();
        cases.push(Case {
            video: rows(&state, vec![video]).await?.remove(0),
            matches,
            verdict,
        });
    }
    render(&ListPage { layout, cases })
}

#[derive(Debug, Deserialize)]
pub struct ResolveForm {
    /// `discard`, `keep_both` or `replace`.
    pub action: String,
    /// The video to replace, for `replace`.
    pub existing_id: Option<i64>,
}

pub async fn resolve(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Form(form): Form<ResolveForm>,
) -> Result<Response, WebError> {
    let decision = match form.action.as_str() {
        "discard" => Decision::Discard,
        "keep_both" => Decision::KeepBoth,
        "replace" => Decision::Replace {
            existing_id: VideoId(form.existing_id.ok_or_else(|| {
                WebError::BadRequest("replace needs the video to replace".into())
            })?),
        },
        other => return Err(WebError::BadRequest(format!("unknown action {other:?}"))),
    };
    state.analyzer.resolve(VideoId(id), decision).await?;
    let msg = match decision {
        Decision::Discard => format!("Video {id} moved to the trash."),
        Decision::KeepBoth => format!("Video {id} is kept and will be filed."),
        Decision::Replace { existing_id } => {
            format!("Video {id} replaces video {}.", existing_id.0)
        }
    };
    Ok(back("/duplicates", &msg))
}
