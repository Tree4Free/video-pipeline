//! Video list, video detail with playback, unsorted videos and manual filing.

use std::collections::HashMap;

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tower::ServiceExt;
use tower_http::services::ServeFile;
use vp_catalog::artists::{self, Artist};
use vp_catalog::external_data::Entity;
use vp_catalog::videos::{self, Video, VideoFilter, VideoStatus};
use vp_catalog::{duplicates, events};
use vp_core::VideoId;
use vp_core::ids::ArtistId;

use super::extensions::{Panel, panels};
use super::{Layout, Notice, back, render};
use crate::forms::Input;
use crate::present::{self, EventLine};
use crate::{WebError, WebState};

/// A video row for tables.
#[derive(Debug, Clone)]
pub struct Row {
    pub id: i64,
    pub status: String,
    pub status_class: &'static str,
    pub name: String,
    pub path: String,
    pub artist: String,
    pub title: String,
    pub duration: String,
    pub size: String,
    /// Suggested artist and title of an unsorted video; empty without a suggestion.
    pub suggested_artist: String,
    pub suggested_title: String,
}

impl Row {
    pub fn new(v: &Video, artist: Option<&str>) -> Self {
        let status = v.status.as_str().to_owned();
        let suggestion = v
            .suggestion
            .clone()
            .filter(|_| v.status == VideoStatus::Unorganized);
        let (suggested_artist, suggested_title) =
            suggestion.map(|s| (s.artist, s.title)).unwrap_or_default();
        Self {
            id: v.id.0,
            status_class: present::status_class(&status),
            status,
            name: v.original_name.clone(),
            path: v.path.as_ref().map(|p| p.to_string()).unwrap_or_default(),
            artist: artist.unwrap_or_default().to_owned(),
            title: v.title.clone().unwrap_or_default(),
            duration: v
                .probe
                .as_ref()
                .map(|p| present::duration(p.duration_s))
                .unwrap_or_default(),
            size: v.size_bytes.map(present::size).unwrap_or_default(),
            suggested_artist,
            suggested_title,
        }
    }
}

/// Artist names by id, for [`rows`]. Load the artists in the same database call as the
/// videos, so a page needs one round trip.
pub fn artist_names(artists: &[Artist]) -> HashMap<ArtistId, &str> {
    artists.iter().map(|a| (a.id, a.name.as_str())).collect()
}

/// Rows with artist names resolved.
pub fn rows(list: &[Video], names: &HashMap<ArtistId, &str>) -> Vec<Row> {
    list.iter().map(|v| row(v, names)).collect()
}

/// A row with the artist name resolved.
pub fn row(video: &Video, names: &HashMap<ArtistId, &str>) -> Row {
    Row::new(
        video,
        video.artist_id.and_then(|id| names.get(&id).copied()),
    )
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
    pub q: Option<String>,
    pub page: Option<usize>,
    pub msg: Option<String>,
}

#[derive(Template)]
#[template(path = "videos.html")]
pub struct ListPage {
    pub layout: Layout,
    pub rows: Vec<Row>,
    pub statuses: Vec<&'static str>,
    pub status: String,
    pub q: String,
    pub page: usize,
    pub more: bool,
}

const PAGE_SIZE: usize = 100;

pub async fn list(
    State(state): State<WebState>,
    Query(query): Query<ListQuery>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/videos", query.msg.clone()).await?;
    let status = query
        .status
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<VideoStatus>())
        .transpose()
        .map_err(WebError::BadRequest)?;
    let page = query.page.unwrap_or(0);
    let filter = VideoFilter {
        status,
        artist_id: None,
        search: query.q.clone().filter(|q| !q.trim().is_empty()),
        limit: PAGE_SIZE + 1,
        offset: page * PAGE_SIZE,
    };
    let (mut list, artists) = state
        .db
        .call(move |c| Ok((videos::list(c, &filter)?, artists::list(c)?)))
        .await?;
    let more = list.len() > PAGE_SIZE;
    list.truncate(PAGE_SIZE);
    render(&ListPage {
        layout,
        rows: rows(&list, &artist_names(&artists)),
        statuses: ALL_STATUSES.to_vec(),
        status: query.status.unwrap_or_default(),
        q: query.q.unwrap_or_default(),
        page,
        more,
    })
}

const ALL_STATUSES: [&str; 10] = [
    "INGESTED",
    "IMPORTED",
    "PROBED",
    "HASHED",
    "DUPLICATE",
    "STORED",
    "UNORGANIZED",
    "REJECTED",
    "REPLACED",
    "DISCARDED",
];

#[derive(Debug)]
pub struct DuplicateLine {
    pub existing_id: i64,
    pub match_type: String,
    pub pct: String,
    pub status: String,
}

#[derive(Template)]
#[template(path = "video.html")]
pub struct DetailPage {
    pub layout: Layout,
    pub row: Row,
    pub video_id: i64,
    pub origin: String,
    pub inbox_relpath: String,
    pub sha256: String,
    pub probe: Vec<(String, String)>,
    pub in_library: bool,
    /// The file exists and can be streamed from `/videos/{id}/file`.
    pub has_file: bool,
    /// The video can be moved to the trash.
    pub can_trash: bool,
    /// The video waits for a duplicate decision (deleting it discards it).
    pub is_duplicate: bool,
    /// Browsers can usually play the container (MP4, MOV, WebM).
    pub playable: bool,
    /// Known artist names for the filing form.
    pub artists: Vec<String>,
    pub rule: String,
    pub duplicates: Vec<DuplicateLine>,
    pub replaced_by: Option<i64>,
    pub timeline: Vec<EventLine>,
    pub extensions: Vec<Panel>,
}

pub async fn detail(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/videos", n.msg).await?;
    let video_id = VideoId(id);
    let (video, dups, timeline, artists) = state
        .db
        .call(move |c| {
            Ok((
                videos::get(c, video_id)?,
                duplicates::for_video(c, video_id)?,
                events::for_video(c, video_id)?,
                artists::list(c)?,
            ))
        })
        .await?;
    let extensions = panels(&state, Entity::Video(video_id)).await?;
    let mut probe = Vec::new();
    if let Some(p) = &video.probe {
        probe.push(("Container".into(), p.container.clone()));
        probe.push((
            "Video".into(),
            format!(
                "{} {}x{}{}{}",
                p.video_codec,
                p.width,
                p.height,
                p.fps.map(|f| format!(" @ {f:.2} fps")).unwrap_or_default(),
                p.bit_depth
                    .map(|b| format!(", {b} bit"))
                    .unwrap_or_default()
            ),
        ));
        probe.push(("HDR".into(), format!("{:?}", p.hdr)));
        probe.push(("Duration".into(), present::duration(p.duration_s)));
        probe.push(("Size".into(), present::size(p.size_bytes as i64)));
        if let Some(b) = p.bitrate {
            probe.push(("Bit rate".into(), format!("{} kbit/s", b / 1000)));
        }
        let audio: Vec<String> = p
            .audio_streams
            .iter()
            .map(|a| {
                format!(
                    "{}{}",
                    a.codec,
                    a.channels.map(|c| format!(" {c} ch")).unwrap_or_default()
                )
            })
            .collect();
        probe.push(("Audio".into(), audio.join(", ")));
    }
    let row = row(&video, &artist_names(&artists));
    let has_file = video
        .path
        .as_ref()
        .is_some_and(|p| state.storage.resolve_existing(p).is_ok());
    let file_name = video
        .path
        .as_ref()
        .map(|p| p.file_name().to_owned())
        .unwrap_or_default();
    render(&DetailPage {
        layout,
        row,
        video_id: id,
        origin: video.origin.as_str().to_owned(),
        inbox_relpath: video.inbox_relpath.clone().unwrap_or_default(),
        sha256: video.sha256.clone().unwrap_or_default(),
        probe,
        in_library: video.status.in_library(),
        has_file,
        can_trash: vp_analyzer::decisions::can_trash(&video),
        is_duplicate: video.status == VideoStatus::Duplicate,
        playable: playable(&file_name),
        artists: artists.into_iter().map(|a| a.name).collect(),
        rule: video.sort_rule.clone().unwrap_or_default(),
        duplicates: dups
            .into_iter()
            .map(|d| DuplicateLine {
                existing_id: d.existing_id.0,
                match_type: format!("{:?}", d.match_type).to_lowercase(),
                pct: format!(
                    "{:.0} % / {:.0} %",
                    d.query_match_pct.unwrap_or(0.0),
                    d.target_match_pct.unwrap_or(0.0)
                ),
                status: d.status.as_str().to_owned(),
            })
            .collect(),
        replaced_by: video.replaced_by.map(|v| v.0),
        timeline: timeline.iter().map(EventLine::new).collect(),
        extensions,
    })
}

/// Whether browsers can usually play a file with this name (by extension).
pub(crate) fn playable(file_name: &str) -> bool {
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "webm")
}

#[derive(Debug, Default, Deserialize)]
pub struct FileQuery {
    /// Any value: send the file as an attachment named after the original file.
    pub download: Option<String>,
}

/// Streams the video's file for the player and, with `?download=1`, as a download named
/// after the original file. Supports range requests, so the browser can seek.
pub async fn file(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Query(query): Query<FileQuery>,
    request: Request,
) -> Result<Response, WebError> {
    let video_id = VideoId(id);
    let video = state.db.call(move |c| videos::get(c, video_id)).await?;
    let path = video
        .path
        .ok_or_else(|| WebError::NotFound(format!("video {id} has no file")))?;
    let physical = state
        .storage
        .resolve_existing(&path)
        .map_err(|e| WebError::NotFound(format!("{path}: {e}")))?;
    // ServeFile never fails; I/O errors become error responses.
    let Ok(response) = ServeFile::new(physical).oneshot(request).await;
    let mut response = response.into_response();
    if query.download.is_some() {
        let name = download_name(&video.original_name, path.file_name());
        if let Ok(value) = HeaderValue::from_str(&content_disposition(&name)) {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, value);
        }
    }
    Ok(response)
}

/// The original file name, with the extension of the stored file (a remux changes it).
fn download_name(original: &str, stored: &str) -> String {
    // "a.b.mp4" -> "a.b"; ".mp4" -> "" (no name).
    let stem = |n: &str| -> String { n.rsplit_once('.').map_or(n, |(s, _)| s).to_owned() };
    let ext = stored
        .rsplit_once('.')
        .filter(|(s, _)| !s.is_empty())
        .map(|(_, e)| e);
    let base = stem(original);
    let base = if base.trim().is_empty() {
        stem(stored)
    } else {
        base
    };
    match ext {
        Some(e) => format!("{base}.{e}"),
        None => base,
    }
}

/// `attachment` with an ASCII fallback name and the UTF-8 name (RFC 6266, RFC 5987).
fn content_disposition(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_are_named_after_the_original_file() {
        assert_eq!(
            download_name("Lena - Sommerlied.mkv", "Sommerlied (2).mp4"),
            "Lena - Sommerlied.mp4"
        );
        assert_eq!(download_name("clip", "clip.mp4"), "clip.mp4");
        assert_eq!(download_name(".mp4", "Song.mp4"), "Song.mp4");
        assert_eq!(
            content_disposition("Café \"x\".mp4"),
            "attachment; filename=\"Caf_ _x_.mp4\"; filename*=UTF-8''Caf%C3%A9%20%22x%22.mp4"
        );
    }
}

#[derive(Template)]
#[template(path = "unsorted.html")]
pub struct UnsortedPage {
    pub layout: Layout,
    pub rows: Vec<Row>,
    pub artists: Vec<String>,
}

pub async fn unsorted(
    State(state): State<WebState>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/unsorted", n.msg).await?;
    let filter = VideoFilter {
        status: Some(VideoStatus::Unorganized),
        limit: 500,
        ..VideoFilter::default()
    };
    let (list, artist_list) = state
        .db
        .call(move |c| Ok((videos::list(c, &filter)?, artists::list(c)?)))
        .await?;
    render(&UnsortedPage {
        layout,
        rows: rows(&list, &artist_names(&artist_list)),
        artists: artist_list.into_iter().map(|a| a.name).collect(),
    })
}

#[derive(Debug, Deserialize)]
pub struct AssignForm {
    pub artist: String,
    pub title: String,
    /// Where to go afterwards.
    pub next: Option<String>,
}

pub async fn assign(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Form(form): Form<AssignForm>,
) -> Result<Response, WebError> {
    let artist = Some(form.artist).filter(|a| !a.trim().is_empty());
    let path = state.sorter.assign(VideoId(id), artist, form.title).await?;
    let next = form
        .next
        .filter(|n| n.starts_with('/'))
        .unwrap_or_else(|| format!("/videos/{id}"));
    Ok(back(&next, &format!("Filed as {path}")))
}

/// Moves a library video to the trash (it is deleted only when the trash is purged).
pub async fn trash(
    State(state): State<WebState>,
    Path(id): Path<i64>,
) -> Result<Response, WebError> {
    let msg = match state.analyzer.trash_video(VideoId(id)).await? {
        Some(path) => format!("Moved to the trash: {path}"),
        None => "The video is already in the trash".to_owned(),
    };
    Ok(back(&format!("/videos/{id}"), &msg))
}
