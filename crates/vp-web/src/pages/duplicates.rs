//! Videos that wait for a duplicate decision.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use vp_analyzer::decisions::Decision;
use vp_catalog::artists;
use vp_catalog::duplicates::{self, Duplicate};
use vp_catalog::videos::{self, VideoFilter, VideoStatus};
use vp_core::VideoId;

use super::videos::{Row, artist_names, row};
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
    // Everything in one database call: a call per case made this page take seconds with many
    // waiting videos.
    let (waiting, open, existing, artists) = state
        .db
        .call(move |c| {
            let waiting = videos::list(c, &filter)?;
            let open = duplicates::list_open(c)?;
            let waiting_ids: HashSet<VideoId> = waiting.iter().map(|v| v.id).collect();
            let mut existing = HashMap::new();
            for d in open.iter().filter(|d| waiting_ids.contains(&d.video_id)) {
                if let Entry::Vacant(e) = existing.entry(d.existing_id) {
                    e.insert(videos::get(c, d.existing_id)?);
                }
            }
            Ok((waiting, open, existing, artists::list(c)?))
        })
        .await?;
    let mut by_video: HashMap<VideoId, Vec<&Duplicate>> = HashMap::new();
    for d in &open {
        by_video.entry(d.video_id).or_default().push(d);
    }
    let names = artist_names(&artists);
    let cases = waiting
        .iter()
        .map(|video| {
            let own = by_video
                .get(&video.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let verdict = match own.iter().find_map(|d| d.new_is_better) {
                Some(true) => "better",
                Some(false) => "worse",
                None => "",
            };
            let matches = own
                .iter()
                .filter_map(|d| {
                    let existing = existing.get(&d.existing_id)?;
                    Some(MatchView {
                        existing: row(existing, &names),
                        match_type: duplicates::match_type_str(d.match_type).to_owned(),
                        query_pct: pct(d.query_match_pct),
                        target_pct: pct(d.target_match_pct),
                    })
                })
                .collect();
            Case {
                video: row(video, &names),
                matches,
                verdict,
            }
        })
        .collect();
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
