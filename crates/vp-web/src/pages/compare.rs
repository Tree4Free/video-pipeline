//! Manual comparison of two videos' frame hashes, to see why a pair is (not) reported as a
//! duplicate and how the thresholds would change that.

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use serde::Deserialize;
use vp_catalog::frames;
use vp_catalog::videos::{self, Video};
use vp_core::VideoId;
use vp_core::events::MatchType;
use vp_matcher::Thresholds;
use vp_matcher::compare::{self, BUCKET_BITS, BUCKETS, Comparison, FrameIn, Side, Verdict};

use super::{Layout, render};
use crate::present;
use crate::{WebError, WebState};

/// Query of `/compare`. Empty fields fall back to the saved matching settings.
#[derive(Debug, Default, Deserialize)]
pub struct CompareQuery {
    pub a: Option<String>,
    pub b: Option<String>,
    pub distance: Option<String>,
    pub quality: Option<String>,
    pub min_hits: Option<String>,
    pub duplicate: Option<String>,
    pub partial: Option<String>,
}

/// A video as shown on the page.
#[derive(Debug)]
pub struct VideoCard {
    pub label: &'static str,
    pub id: i64,
    pub name: String,
    pub status: String,
    pub status_class: &'static str,
    pub duration: String,
    pub resolution: String,
    pub frames: usize,
    pub rate: String,
    pub profile: String,
    pub sha256: String,
}

/// One direction ("how much of A is in B").
#[derive(Debug)]
pub struct Direction {
    pub from: &'static str,
    pub to: &'static str,
    pub usable: usize,
    pub frames: usize,
    pub covered: usize,
    pub pct: String,
    pub sample: usize,
    pub sample_hits: usize,
    pub is_query: bool,
    pub offset: String,
    pub histogram: Vec<Bar>,
    /// CSS class per frame for the timeline strip.
    pub strip: Vec<&'static str>,
    pub rows: Vec<FrameRow>,
}

#[derive(Debug)]
pub struct Bar {
    pub label: String,
    pub count: usize,
    pub width: u32,
    pub within: bool,
}

#[derive(Debug)]
pub struct FrameRow {
    pub index: usize,
    pub time: String,
    pub quality: u8,
    pub usable: bool,
    pub hash: String,
    pub nearest: String,
    pub distance: String,
    pub class: &'static str,
}

#[derive(Debug)]
pub struct WhatIfRow {
    pub tolerance: u32,
    pub a_pct: String,
    pub b_pct: String,
    pub result: String,
    pub current: bool,
}

#[derive(Debug)]
pub struct Outcome {
    pub cards: Vec<VideoCard>,
    pub verdict: String,
    pub verdict_class: &'static str,
    pub explanation: String,
    pub directions: Vec<Direction>,
    pub what_if: Vec<WhatIfRow>,
    pub same_profile: bool,
}

#[derive(Template)]
#[template(path = "compare.html")]
pub struct ComparePage {
    pub layout: Layout,
    pub a: String,
    pub b: String,
    pub t: Thresholds,
    pub saved: Thresholds,
    pub result: Option<Outcome>,
}

fn parse<T: std::str::FromStr>(v: &Option<String>, name: &str) -> Result<Option<T>, WebError> {
    match v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => s
            .trim_start_matches('#')
            .parse()
            .map(Some)
            .map_err(|_| WebError::BadRequest(format!("{name}: not a valid value: {s}"))),
    }
}

pub async fn page(
    State(state): State<WebState>,
    Query(query): Query<CompareQuery>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/videos", None).await?;
    let saved = state
        .db
        .call(|c| vp_matcher::settings::load(c))
        .await?
        .thresholds;
    let mut t = saved;
    if let Some(v) = parse(&query.distance, "distance tolerance")? {
        t.distance_tolerance = v;
    }
    if let Some(v) = parse(&query.quality, "quality tolerance")? {
        t.quality_tolerance = v;
    }
    if let Some(v) = parse(&query.min_hits, "candidate hits")? {
        t.candidate_min_hits = v;
    }
    if let Some(v) = parse(&query.duplicate, "duplicate percent")? {
        t.match_percent_duplicate = v;
    }
    if let Some(v) = parse(&query.partial, "partial percent")? {
        t.match_percent_partial = v;
    }
    t.validate().map_err(WebError::BadRequest)?;

    let a: Option<i64> = parse(&query.a, "video A")?;
    let b: Option<i64> = parse(&query.b, "video B")?;
    let result = match (a, b) {
        (Some(a), Some(b)) => Some(run(&state, VideoId(a), VideoId(b), t).await?),
        _ => None,
    };
    render(&ComparePage {
        layout,
        a: a.map(|v| v.to_string()).unwrap_or_default(),
        b: b.map(|v| v.to_string()).unwrap_or_default(),
        t,
        saved,
        result,
    })
}

async fn run(state: &WebState, a: VideoId, b: VideoId, t: Thresholds) -> Result<Outcome, WebError> {
    let (va, fa, vb, fb) = state
        .db
        .call(move |c| {
            Ok((
                videos::get(c, a)?,
                frames::load(c, a)?,
                videos::get(c, b)?,
                frames::load(c, b)?,
            ))
        })
        .await?;
    let to_in = |f: &[frames::Frame]| -> Vec<FrameIn> {
        f.iter()
            .map(|f| FrameIn {
                timestamp_s: f.timestamp_s,
                quality: f.quality,
                hash: f.hash,
            })
            .collect()
    };
    let (ia, ib) = (to_in(&fa), to_in(&fb));
    let a_is_query = a_was_matched_later(&va, &vb);
    let sha_a = va.sha256.clone().unwrap_or_default();
    let sha_b = vb.sha256.clone().unwrap_or_default();
    // Every frame against every frame: run off the async threads.
    let (c, ia, ib) = tokio::task::spawn_blocking(move || {
        let c = compare::compare(&ia, &sha_a, &ib, &sha_b, a_is_query, &t);
        (c, ia, ib)
    })
    .await
    .map_err(|e| WebError::Internal(e.to_string()))?;
    Ok(present_result(&va, &ia, &vb, &ib, &c, &t))
}

/// The match job checks videos one at a time; the one checked later was the query.
fn a_was_matched_later(a: &Video, b: &Video) -> bool {
    match (&a.matched_at, &b.matched_at) {
        (Some(x), Some(y)) if x != y => x > y,
        (Some(_), None) => false,
        (None, Some(_)) => true,
        _ => a.id.0 > b.id.0,
    }
}

fn card(label: &'static str, v: &Video, frames: &[FrameIn]) -> VideoCard {
    let status = v.status.as_str().to_owned();
    let duration_s = v.probe.as_ref().map(|p| p.duration_s).or_else(|| {
        frames
            .last()
            .zip(frames.first())
            .map(|(l, f)| l.timestamp_s - f.timestamp_s)
    });
    let rate = match duration_s {
        Some(d) if d > 0.0 && !frames.is_empty() => {
            let fps = frames.len() as f64 / d;
            format!("{fps:.2} frames/s (one every {:.1} s)", 1.0 / fps)
        }
        _ => String::new(),
    };
    VideoCard {
        label,
        id: v.id.0,
        name: v.title.clone().unwrap_or_else(|| v.original_name.clone()),
        status_class: present::status_class(&status),
        status,
        duration: v
            .probe
            .as_ref()
            .map(|p| present::duration(p.duration_s))
            .unwrap_or_default(),
        resolution: v
            .probe
            .as_ref()
            .map(|p| format!("{}x{}", p.width, p.height))
            .unwrap_or_default(),
        frames: frames.len(),
        rate,
        profile: v.hash_profile.clone().unwrap_or_default(),
        sha256: v.sha256.clone().unwrap_or_default(),
    }
}

fn pct(v: f64) -> String {
    format!("{v:.1} %")
}

fn match_name(m: Option<MatchType>) -> String {
    match m {
        Some(m) => format!("{m:?}").to_lowercase(),
        None => "no match".into(),
    }
}

/// Colour of a frame by its distance to the closest frame of the other video.
fn distance_class(distance: Option<u32>, tolerance: u32) -> &'static str {
    match distance {
        None => "bg-slate-200",
        Some(d) if d <= tolerance => "bg-emerald-500",
        Some(d) if d <= tolerance.saturating_mul(2) => "bg-amber-400",
        Some(_) => "bg-rose-500",
    }
}

fn time(s: f64) -> String {
    let total = s.max(0.0);
    let m = (total / 60.0).floor();
    format!("{}:{:04.1}", m as u64, total - m * 60.0)
}

fn direction(
    from: &'static str,
    to: &'static str,
    own: &[FrameIn],
    side: &Side,
    is_query: bool,
    t: &Thresholds,
) -> Direction {
    let tol = t.distance_tolerance;
    let max = side.histogram.iter().copied().max().unwrap_or(0).max(1);
    let histogram = side
        .histogram
        .iter()
        .enumerate()
        .map(|(i, &count)| {
            let lo = i as u32 * BUCKET_BITS;
            let label = if i + 1 == BUCKETS {
                format!("{lo}+")
            } else {
                format!("{lo}–{}", lo + BUCKET_BITS - 1)
            };
            Bar {
                label,
                count,
                width: (100 * count / max) as u32,
                within: lo <= tol,
            }
        })
        .collect();
    let distance = |i: usize| side.nearest[i].map(|n| n.distance);
    let rows = own
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let usable = f.quality >= t.quality_tolerance;
            let n = side.nearest[i];
            FrameRow {
                index: i,
                time: time(f.timestamp_s),
                quality: f.quality,
                usable,
                hash: f.hash.iter().map(|b| format!("{b:02x}")).collect(),
                nearest: n
                    .map(|n| format!("#{} at {}", n.frame, time(n.timestamp_s)))
                    .unwrap_or_default(),
                distance: n.map(|n| n.distance.to_string()).unwrap_or_default(),
                class: if usable {
                    distance_class(distance(i), tol)
                } else {
                    "bg-slate-200"
                },
            }
        })
        .collect();
    Direction {
        from,
        to,
        usable: side.usable,
        frames: side.frames,
        covered: side.covered,
        pct: pct(side.match_pct),
        sample: side.sample,
        sample_hits: side.sample_hits,
        is_query,
        offset: side
            .offset_s
            .map(|o| {
                if o >= 0.0 {
                    format!("{from} starts at about {} in {to}", time(o))
                } else {
                    format!("{to} starts at about {} in {from}", time(-o))
                }
            })
            .unwrap_or_default(),
        histogram,
        strip: (0..own.len())
            .map(|i| {
                if own[i].quality >= t.quality_tolerance {
                    distance_class(distance(i), tol)
                } else {
                    "bg-slate-200"
                }
            })
            .collect(),
        rows,
    }
}

fn present_result(
    va: &Video,
    fa: &[FrameIn],
    vb: &Video,
    fb: &[FrameIn],
    c: &Comparison,
    t: &Thresholds,
) -> Outcome {
    let (query, other) = if c.a_is_query { ("A", "B") } else { ("B", "A") };
    let (verdict, verdict_class, explanation) = match &c.verdict {
        Verdict::Exact => (
            "Exact match".to_owned(),
            "bg-violet-100 text-violet-800",
            "Both files have the same SHA-256.".to_owned(),
        ),
        Verdict::NoUsableFrames => (
            "Not comparable".to_owned(),
            "bg-slate-200 text-slate-700",
            format!(
                "One video has no frames with a quality of at least {} (or was not hashed yet).",
                t.quality_tolerance
            ),
        ),
        Verdict::NotCandidate { hits, needed } => (
            "Not detected: no candidate".to_owned(),
            "bg-rose-100 text-rose-800",
            format!(
                "The match job checked {query} (matched later) against the library. Only {hits} of \
                 its {} sample frames have a frame of {other} within {} bits; {needed} are needed \
                 before the full comparison runs. Raise the distance tolerance or lower the \
                 candidate hits.",
                if c.a_is_query { c.a.sample } else { c.b.sample },
                t.distance_tolerance
            ),
        ),
        Verdict::BelowThresholds => (
            "Not detected: below thresholds".to_owned(),
            "bg-amber-100 text-amber-800",
            format!(
                "{other} is a candidate for {query}, but A in B ({}) and B in A ({}) both stay \
                 below the partial threshold of {} %.",
                pct(c.a.match_pct),
                pct(c.b.match_pct),
                t.match_percent_partial
            ),
        ),
        Verdict::Match(m) => (
            format!("Detected: {}", match_name(Some(*m))),
            "bg-emerald-100 text-emerald-800",
            match m {
                MatchType::Perceptual => {
                    format!("Both directions reach {} %.", t.match_percent_duplicate)
                }
                _ => format!(
                    "At least one direction reaches {} %: one video contains the other.",
                    t.match_percent_partial
                ),
            },
        ),
    };
    let cards = vec![card("A", va, fa), card("B", vb, fb)];
    Outcome {
        same_profile: cards[0].profile == cards[1].profile,
        cards,
        verdict,
        verdict_class,
        explanation,
        directions: vec![
            direction("A", "B", fa, &c.a, c.a_is_query, t),
            direction("B", "A", fb, &c.b, !c.a_is_query, t),
        ],
        what_if: c
            .what_if
            .iter()
            .map(|w| WhatIfRow {
                tolerance: w.tolerance,
                a_pct: pct(w.a_pct),
                b_pct: pct(w.b_pct),
                result: match_name(w.match_type),
                current: w.tolerance == t.distance_tolerance,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_minutes_and_seconds() {
        assert_eq!(time(0.0), "0:00.0");
        assert_eq!(time(75.25), "1:15.2");
    }
}
