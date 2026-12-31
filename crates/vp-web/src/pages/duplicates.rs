//! Videos that wait for a duplicate decision.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use vp_analyzer::decisions::Decision;
use vp_analyzer::quality::{Comparison, Criterion, Verdict};
use vp_catalog::artists;
use vp_catalog::duplicates::{self, Duplicate};
use vp_catalog::videos::{self, Video, VideoFilter, VideoStatus};
use vp_core::VideoId;
use vp_core::events::MatchType;
use vp_core::ids::ArtistId;
use vp_core::probe::ProbeInfo;

use super::videos::{Row, artist_names, playable, row};
use super::{Layout, Notice, back, render};
use crate::present;
use crate::{WebError, WebState};

/// A video file as shown in the side-by-side review.
#[derive(Debug)]
pub struct Side {
    pub row: Row,
    /// The video has a file path. Whether the file is really on disk is checked by
    /// [`player`] only when its card is opened: on a busy pool (e.g. while ingesting) one
    /// check per video made this page take up to a minute.
    pub has_file: bool,
    /// Browsers can usually play the container.
    pub playable: bool,
}

/// One line of the side-by-side metadata table.
#[derive(Debug)]
pub struct Fact {
    pub label: &'static str,
    pub new: String,
    pub existing: String,
    /// `"new"`, `"existing"` or `""`: which side the quality comparison prefers on this line.
    pub better: &'static str,
    /// What the quality comparison looked at, for the tooltip.
    pub hint: String,
}

/// One match of a waiting video: the new video next to a library video.
#[derive(Debug)]
pub struct Pair {
    pub existing: Side,
    /// Short text of the match type, e.g. "Same video".
    pub kind: String,
    /// One sentence on what the match means.
    pub kind_detail: String,
    pub exact: bool,
    /// How much of the new video is found in the library video.
    pub new_in_existing: String,
    pub new_in_existing_width: u32,
    /// How much of the library video is found in the new video.
    pub existing_in_new: String,
    pub existing_in_new_width: u32,
    /// Headline percentage: the larger direction.
    pub headline: String,
    pub facts: Vec<Fact>,
    /// `"new"`, `"existing"` or `""` when there is nothing to go by.
    pub recommend: &'static str,
    /// Why, in one sentence.
    pub reason: String,
}

/// A waiting video with its matches.
#[derive(Debug)]
pub struct Case {
    pub new: Side,
    pub pairs: Vec<Pair>,
}

impl Case {
    /// The first pair, which the collapsed card summarises.
    pub fn main(&self) -> Option<&Pair> {
        self.pairs.first()
    }
}

#[derive(Template)]
#[template(path = "duplicates.html")]
pub struct ListPage {
    pub layout: Layout,
    pub cases: Vec<Case>,
    /// Waiting videos that are the identical file of a library video, also those beyond the
    /// cases shown.
    pub identical: usize,
}

fn pct(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.0} %")).unwrap_or_else(|| "–".into())
}

fn width(v: Option<f64>) -> u32 {
    v.map(|v| v.clamp(0.0, 100.0).round() as u32).unwrap_or(0)
}

fn side(video: &Video, names: &HashMap<ArtistId, &str>) -> Side {
    let has_file = video.path.is_some();
    let file_name = video
        .path
        .as_ref()
        .map(|p| p.file_name().to_owned())
        .unwrap_or_default();
    Side {
        row: row(video, names),
        has_file,
        playable: playable(&file_name),
    }
}

/// The values compared, per metadata line, with the line each quality criterion belongs to.
fn facts(new: &Video, existing: &Video, comparison: Option<&Comparison>) -> Vec<Fact> {
    let criterion =
        |c: Criterion| comparison.and_then(|cmp| cmp.criteria.iter().find(|r| r.criterion == c));
    let better = |c: Criterion| match criterion(c).map(|r| r.verdict) {
        Some(Verdict::NewBetter) => "new",
        Some(Verdict::ExistingBetter) => "existing",
        _ => "",
    };
    let hint = |c: Criterion| {
        criterion(c)
            .map(|r| format!("Compared: {} (new) vs {} (library)", r.new, r.existing))
            .unwrap_or_default()
    };
    let probe = |v: &Video, f: &dyn Fn(&ProbeInfo) -> String| {
        v.probe.as_ref().map(f).unwrap_or_else(|| "–".into())
    };
    let line = |label, f: &dyn Fn(&ProbeInfo) -> String, c: Option<Criterion>| Fact {
        label,
        new: probe(new, f),
        existing: probe(existing, f),
        better: c.map(better).unwrap_or(""),
        hint: c.map(hint).unwrap_or_default(),
    };
    let size = |v: &Video| {
        v.size_bytes
            .map(present::size)
            .unwrap_or_else(|| "–".into())
    };
    vec![
        line(
            "Resolution",
            &|p| format!("{}x{}", p.width, p.height),
            Some(Criterion::Resolution),
        ),
        line(
            "Duration",
            &|p| present::duration(p.duration_s),
            Some(Criterion::Duration),
        ),
        Fact {
            label: "File size",
            new: size(new),
            existing: size(existing),
            better: "",
            hint: String::new(),
        },
        line("Container", &|p| p.container.clone(), None),
        line(
            "Video",
            &|p| {
                format!(
                    "{}{}",
                    p.video_codec,
                    p.fps.map(|f| format!(" · {f:.2} fps")).unwrap_or_default()
                )
            },
            None,
        ),
        line(
            "Bit rate",
            &|p| {
                p.bitrate
                    .map(|b| format!("{} kbit/s", b / 1000))
                    .unwrap_or_else(|| "–".into())
            },
            Some(Criterion::EffectiveQuality),
        ),
        line(
            "Color",
            &|p| {
                format!(
                    "{}{}",
                    format!("{:?}", p.hdr).to_uppercase(),
                    p.bit_depth
                        .map(|b| format!(" · {b} bit"))
                        .unwrap_or_default()
                )
            },
            Some(Criterion::ColorDepthHdr),
        ),
        line(
            "Audio",
            &|p| {
                let tracks: Vec<String> = p
                    .audio_streams
                    .iter()
                    .map(|a| {
                        format!(
                            "{}{}{}",
                            a.codec,
                            a.channels.map(|c| format!(" {c} ch")).unwrap_or_default(),
                            a.bitrate
                                .map(|b| format!(" {} kbit/s", b / 1000))
                                .unwrap_or_default()
                        )
                    })
                    .collect();
                if tracks.is_empty() {
                    "none".into()
                } else {
                    tracks.join(", ")
                }
            },
            Some(Criterion::Audio),
        ),
    ]
}

/// What the match type means for the user.
fn kind(d: &Duplicate) -> (String, String) {
    match d.match_type {
        MatchType::Exact => (
            "Identical file".into(),
            "Both files are byte for byte the same.".into(),
        ),
        MatchType::Perceptual => (
            "Same video".into(),
            "Both videos show the same content.".into(),
        ),
        MatchType::Partial => {
            let new_in = d.query_match_pct.unwrap_or(0.0);
            let existing_in = d.target_match_pct.unwrap_or(0.0);
            if new_in >= existing_in {
                (
                    "Part of a library video".into(),
                    "The new video is contained in the library video, which is longer or has more content."
                        .into(),
                )
            } else {
                (
                    "Contains a library video".into(),
                    "The library video is contained in the new video, which is longer or has more content."
                        .into(),
                )
            }
        }
    }
}

/// Which video to keep, and why.
fn recommend(d: &Duplicate, comparison: Option<&Comparison>) -> (&'static str, String) {
    if d.match_type == MatchType::Exact {
        return (
            "existing",
            "The files are identical, so the library copy is enough.".into(),
        );
    }
    let Some(c) = comparison else {
        return (
            "",
            "No quality comparison: the technical data is missing.".into(),
        );
    };
    let reasons = |want: Verdict| {
        c.criteria
            .iter()
            .filter(|r| r.verdict == want)
            .map(|r| criterion_name(r.criterion))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if c.new_is_better {
        (
            "new",
            format!("The new video is better: {}.", reasons(Verdict::NewBetter)),
        )
    } else if c.score < 0.0 {
        (
            "existing",
            format!(
                "The library video is better: {}.",
                reasons(Verdict::ExistingBetter)
            ),
        )
    } else {
        (
            "existing",
            "Both have the same quality, so the library copy is enough.".into(),
        )
    }
}

fn criterion_name(c: Criterion) -> &'static str {
    match c {
        Criterion::Resolution => "resolution",
        Criterion::Duration => "duration",
        Criterion::ColorDepthHdr => "color depth / HDR",
        Criterion::EffectiveQuality => "bit rate for its codec",
        Criterion::Audio => "audio",
    }
}

fn pair(new: &Video, existing: &Video, d: &Duplicate, names: &HashMap<ArtistId, &str>) -> Pair {
    let comparison: Option<Comparison> = d
        .comparison
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let (kind, kind_detail) = kind(d);
    let (recommend, reason) = recommend(d, comparison.as_ref());
    let headline = match (d.query_match_pct, d.target_match_pct) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    Pair {
        existing: side(existing, names),
        kind,
        kind_detail,
        exact: d.match_type == MatchType::Exact,
        new_in_existing: pct(d.query_match_pct),
        new_in_existing_width: width(d.query_match_pct),
        existing_in_new: pct(d.target_match_pct),
        existing_in_new_width: width(d.target_match_pct),
        headline: if d.match_type == MatchType::Exact {
            "100 %".into()
        } else {
            pct(headline)
        },
        facts: facts(new, existing, comparison.as_ref()),
        recommend,
        reason,
    }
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
    let (waiting, open, existing, artists, identical) = state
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
            let identical: HashSet<VideoId> = duplicates::identical_to_library(c)?
                .into_iter()
                .map(|(new, _)| new)
                .collect();
            Ok((waiting, open, existing, artists::list(c)?, identical.len()))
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
            let pairs = own
                .iter()
                .filter_map(|d| {
                    let existing = existing.get(&d.existing_id)?;
                    Some(pair(video, existing, d, &names))
                })
                .collect();
            Case {
                new: side(video, &names),
                pairs,
            }
        })
        .collect();
    render(&ListPage {
        layout,
        cases,
        identical,
    })
}

/// The player of one video, or "File not found".
#[derive(Template)]
#[template(path = "video_player.html")]
pub struct PlayerFragment {
    pub id: i64,
    pub has_file: bool,
}

/// Checks that the video's file is on disk and returns its player. Loaded by the duplicates
/// page when a card is opened, so the list itself touches no files.
pub async fn player(
    State(state): State<WebState>,
    Path(id): Path<i64>,
) -> Result<Response, WebError> {
    let video_id = VideoId(id);
    let video = state.db.call(move |c| videos::get(c, video_id)).await?;
    let storage = state.storage.clone();
    let has_file = match video.path {
        Some(path) => tokio::task::spawn_blocking(move || storage.resolve_existing(&path).is_ok())
            .await
            .unwrap_or(false),
        None => false,
    };
    render(&PlayerFragment { id, has_file })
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
        Decision::Discard => {
            format!("Kept the library video. The new video #{id} moved to the trash.")
        }
        Decision::KeepBoth => format!("Kept both. The new video #{id} will be filed."),
        Decision::Replace { existing_id } => format!(
            "Kept the new video #{id}. The library video #{} moved to the trash.",
            existing_id.0
        ),
    };
    Ok(back("/duplicates", &msg))
}

/// Keeps the library video for every waiting video that is the identical file.
pub async fn keep_library_for_identical(
    State(state): State<WebState>,
) -> Result<Response, WebError> {
    let r = state.analyzer.keep_library_for_identical().await?;
    let mut msg = match r.discarded {
        0 => "No identical files moved.".to_owned(),
        1 => "Kept the library video. 1 identical new file moved to the trash.".to_owned(),
        n => format!("Kept the library videos. {n} identical new files moved to the trash."),
    };
    if r.skipped > 0 {
        msg.push_str(&format!(
            " {} skipped: the library file is missing or the new file could not be moved.",
            r.skipped
        ));
    }
    Ok(back("/duplicates", &msg))
}
