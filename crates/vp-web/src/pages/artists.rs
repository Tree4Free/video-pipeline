//! Artists: list, suggestions, aliases, rename, merge (one or several) and delete. Renames and merges move the files of the
//! affected videos to their new folder.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use vp_catalog::DbError;
use vp_catalog::artists;
use vp_catalog::external_data::{self, Entity};
use vp_catalog::videos::{self, VideoFilter};
use vp_core::VideoId;
use vp_core::events::EventKind;
use vp_core::ids::ArtistId;

use super::extensions::{Panel, panels};
use super::videos::{Row, artist_names, rows};
use super::{Layout, Notice, back, encode, render};
use crate::forms::Input;
use crate::{WebError, WebState};

#[derive(Debug)]
pub struct ArtistLine {
    pub id: i64,
    pub name: String,
    pub aliases: String,
    pub videos: i64,
    /// Ticked for a bulk merge.
    pub selected: bool,
}

/// A suggested artist with its unsorted videos.
#[derive(Debug)]
pub struct SuggestionLine {
    pub name: String,
    pub count: usize,
    /// The first videos: id and original name.
    pub videos: Vec<(i64, String)>,
    /// Number of videos that are not listed.
    pub more: usize,
}

/// Videos listed per suggestion.
const SUGGESTION_VIDEOS: usize = 3;

impl SuggestionLine {
    fn new(s: artists::ArtistSuggestion) -> Self {
        let count = s.videos.len();
        Self {
            name: s.name,
            count,
            videos: s
                .videos
                .into_iter()
                .take(SUGGESTION_VIDEOS)
                .map(|v| (v.id.0, v.original_name))
                .collect(),
            more: count.saturating_sub(SUGGESTION_VIDEOS),
        }
    }
}

#[derive(Template)]
#[template(path = "artists.html")]
pub struct ListPage {
    pub layout: Layout,
    pub artists: Vec<ArtistLine>,
    /// Suggested artists; a search does not filter them.
    pub suggestions: Vec<SuggestionLine>,
    /// Names of all artists, to pick an existing one for a suggestion.
    pub names: Vec<String>,
    pub q: String,
    /// New name typed for the bulk merge.
    pub merge_name: String,
}

/// Fields of the bulk merge form, also part of the list's query so that a search keeps them.
/// `id` repeats, which form structs do not support.
#[derive(Debug, Default)]
struct Selection {
    ids: Vec<ArtistId>,
    name: String,
}

impl Selection {
    fn new(fields: &[(String, String)]) -> Self {
        let mut out = Self::default();
        for (key, value) in fields {
            match key.as_str() {
                "id" => out.ids.extend(value.parse().ok().map(ArtistId)),
                "name" => out.name = vp_core::paths::nfc(value.trim()),
                _ => {}
            }
        }
        out
    }
}

pub async fn list(
    State(state): State<WebState>,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<Response, WebError> {
    let selection = Selection::new(&query);
    let field = |key: &str| query.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let layout = Layout::new(&state, "/artists", field("msg")).await?;
    let (list, counts, suggestions) = state
        .db
        .call(|c| {
            Ok((
                artists::list(c)?,
                artists::video_counts(c)?,
                artists::suggestions(c)?,
            ))
        })
        .await?;
    let names = list.iter().map(|a| a.name.clone()).collect();
    let q = field("q").unwrap_or_default();
    let needle = artists::key(&q);
    let mut artists: Vec<ArtistLine> = list
        .into_iter()
        .filter(|a| {
            needle.is_empty()
                || selection.ids.contains(&a.id)
                || artists::key(&a.name).contains(&needle)
                || a.aliases.iter().any(|x| artists::key(x).contains(&needle))
        })
        .map(|a| ArtistLine {
            id: a.id.0,
            videos: counts.get(&a.id).copied().unwrap_or(0),
            aliases: a.aliases.join(", "),
            selected: selection.ids.contains(&a.id),
            name: a.name,
        })
        .collect();
    // Selected artists stay in view, whatever is searched for next.
    artists.sort_by_key(|a| !a.selected);
    render(&ListPage {
        layout,
        artists,
        suggestions: suggestions.into_iter().map(SuggestionLine::new).collect(),
        names,
        q,
        merge_name: selection.name,
    })
}

#[derive(Debug, Deserialize)]
pub struct NameForm {
    pub name: String,
}

pub async fn add(
    State(state): State<WebState>,
    Form(form): Form<NameForm>,
) -> Result<Response, WebError> {
    let name = vp_core::paths::nfc(form.name.trim());
    if name.is_empty() {
        return Err(WebError::BadRequest("the name is empty".into()));
    }
    let n = name.clone();
    let (id, created) = state
        .db
        .call(move |c| artists::find_or_create(c, &n))
        .await?;
    if !created {
        return Ok(back(
            &format!("/artists/{}", id.0),
            "This artist exists already.",
        ));
    }
    state.bus.publish(
        None,
        EventKind::ArtistAdded {
            artist_id: id,
            name: name.clone(),
        },
    );
    Ok(back(
        &format!("/artists/{}", id.0),
        &format!("Added {name}."),
    ))
}

#[derive(Debug, Deserialize)]
pub struct AcceptForm {
    /// The suggested name.
    pub suggestion: String,
    /// The name to file under: the suggestion, a correction of it or an existing artist.
    pub name: String,
}

/// Adds the suggested artist and files its videos.
pub async fn accept_suggestion(
    State(state): State<WebState>,
    Form(form): Form<AcceptForm>,
) -> Result<Response, WebError> {
    let name = vp_core::paths::nfc(form.name.trim());
    if name.is_empty() {
        return Err(WebError::BadRequest("the name is empty".into()));
    }
    let result = state
        .sorter
        .accept_suggestion(&form.suggestion, &name)
        .await?;
    let msg = if !result.failed.is_empty() {
        let failed: Vec<String> = result
            .failed
            .iter()
            .map(|(id, e)| format!("#{}: {e}", id.0))
            .collect();
        format!(
            "{} video(s) filed under {name}, {} failed: {}",
            result.filed,
            failed.len(),
            failed.join("; ")
        )
    } else if result.filed == 0 {
        "This suggestion is no longer open.".to_owned()
    } else {
        format!("{} video(s) filed under {name}.", result.filed)
    };
    Ok(back("/artists", &msg))
}

#[derive(Debug, Deserialize)]
pub struct RejectForm {
    pub suggestion: String,
}

/// Drops a suggestion; its videos stay unsorted.
pub async fn reject_suggestion(
    State(state): State<WebState>,
    Form(form): Form<RejectForm>,
) -> Result<Response, WebError> {
    let name = form.suggestion.clone();
    let count = state
        .db
        .call(move |c| artists::reject_suggestion(c, &name))
        .await?;
    let msg = if count == 0 {
        "This suggestion is no longer open.".to_owned()
    } else {
        format!(
            "Rejected {}. {count} video(s) stay unsorted.",
            form.suggestion
        )
    };
    Ok(back("/artists", &msg))
}

#[derive(Template)]
#[template(path = "artist.html")]
pub struct DetailPage {
    pub layout: Layout,
    pub id: i64,
    pub name: String,
    pub aliases: Vec<String>,
    pub rows: Vec<Row>,
    pub others: Vec<(i64, String)>,
    pub extensions: Vec<Panel>,
}

pub async fn detail(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/artists", n.msg).await?;
    let artist_id = ArtistId(id);
    let filter = VideoFilter {
        artist_id: Some(artist_id),
        limit: 1000,
        ..VideoFilter::default()
    };
    let (artist, list, all) = state
        .db
        .call(move |c| {
            Ok((
                artists::get(c, artist_id)?,
                videos::list(c, &filter)?,
                artists::list(c)?,
            ))
        })
        .await?;
    let extensions = panels(&state, Entity::Artist(artist_id)).await?;
    render(&DetailPage {
        layout,
        extensions,
        id,
        name: artist.name,
        aliases: artist.aliases,
        rows: rows(&list, &artist_names(&all)),
        others: all
            .into_iter()
            .filter(|a| a.id != artist_id)
            .map(|a| (a.id.0, a.name))
            .collect(),
    })
}

/// Moves the files of these videos to the folders that their artist and title now give.
/// Returns a summary for the notice.
async fn refile(state: &WebState, ids: Vec<VideoId>) -> String {
    let (mut moved, mut failed) = (0, Vec::new());
    for id in ids {
        match state.sorter.refile_current(id).await {
            Ok(_) => moved += 1,
            Err(e) => {
                tracing::warn!(video_id = id.0, error = %e, "refile after artist change failed");
                failed.push(format!("#{}: {e}", id.0));
            }
        }
    }
    if failed.is_empty() {
        format!("{moved} file(s) moved.")
    } else {
        format!(
            "{moved} file(s) moved, {} failed: {}",
            failed.len(),
            failed.join("; ")
        )
    }
}

/// Videos of an artist that live in the library.
async fn library_videos(state: &WebState, id: ArtistId) -> Result<Vec<VideoId>, WebError> {
    let filter = VideoFilter {
        artist_id: Some(id),
        limit: 1_000_000,
        ..VideoFilter::default()
    };
    Ok(state
        .db
        .call(move |c| videos::list(c, &filter))
        .await?
        .into_iter()
        .filter(|v| v.status.in_library())
        .map(|v| v.id)
        .collect())
}

pub async fn rename(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Form(form): Form<NameForm>,
) -> Result<Response, WebError> {
    let name = vp_core::paths::nfc(form.name.trim());
    if name.is_empty() {
        return Err(WebError::BadRequest("the name is empty".into()));
    }
    let n = name.clone();
    let old_name = state
        .db
        .call(move |c| {
            let old = artists::get(c, ArtistId(id))?.name;
            artists::rename(c, ArtistId(id), &n)?;
            Ok(old)
        })
        .await?;
    if old_name != name {
        state.bus.publish(
            None,
            EventKind::ArtistRenamed {
                artist_id: ArtistId(id),
                name: name.clone(),
                old_name,
            },
        );
    }
    let ids = library_videos(&state, ArtistId(id)).await?;
    let summary = refile(&state, ids).await;
    Ok(back(
        &format!("/artists/{id}"),
        &format!("Renamed to {name}. {summary}"),
    ))
}

#[derive(Debug, Deserialize)]
pub struct AliasForm {
    pub alias: String,
}

fn aliases_changed(state: &WebState, id: i64, name: String) {
    state.bus.publish(
        None,
        EventKind::ArtistAliasesChanged {
            artist_id: ArtistId(id),
            name,
        },
    );
}

pub async fn add_alias(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Form(form): Form<AliasForm>,
) -> Result<Response, WebError> {
    let alias = vp_core::paths::nfc(form.alias.trim());
    let a = alias.clone();
    let name = state
        .db
        .call(move |c| {
            artists::add_alias(c, ArtistId(id), &a)?;
            Ok(artists::get(c, ArtistId(id))?.name)
        })
        .await?;
    aliases_changed(&state, id, name);
    Ok(back(
        &format!("/artists/{id}"),
        &format!("Alias {alias} added."),
    ))
}

pub async fn remove_alias(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Form(form): Form<AliasForm>,
) -> Result<Response, WebError> {
    let alias = form.alias.clone();
    let name = state
        .db
        .call(move |c| {
            artists::remove_alias(c, ArtistId(id), &alias)?;
            Ok(artists::get(c, ArtistId(id))?.name)
        })
        .await?;
    aliases_changed(&state, id, name);
    Ok(back(
        &format!("/artists/{id}"),
        &format!("Alias {} removed.", form.alias),
    ))
}

#[derive(Debug, Deserialize)]
pub struct MergeForm {
    pub into: i64,
}

pub async fn merge(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Form(form): Form<MergeForm>,
) -> Result<Response, WebError> {
    let into = ArtistId(form.into);
    let merged_id = ArtistId(id);
    let (moved, event) = state
        .db
        .call(move |c| {
            let merged_name = artists::get(c, merged_id)?.name;
            let merged_external = external_data::all(c, Entity::Artist(merged_id))?.into();
            let moved = artists::merge(c, merged_id, into)?;
            let event = EventKind::ArtistMerged {
                artist_id: into,
                name: artists::get(c, into)?.name,
                merged_id,
                merged_name,
                merged_external,
            };
            Ok((moved, event))
        })
        .await?;
    state.bus.publish(None, event);
    let library: Vec<VideoId> = library_videos(&state, into)
        .await?
        .into_iter()
        .filter(|v| moved.contains(v))
        .collect();
    let summary = refile(&state, library).await;
    Ok(back(
        &format!("/artists/{}", into.0),
        &format!("Merged. {summary}"),
    ))
}

/// Merges the selected artists into one with a new name.
pub async fn merge_many(
    State(state): State<WebState>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, WebError> {
    let Selection { ids, name } = Selection::new(&fields);
    let (i, n) = (ids.clone(), name.clone());
    let result = state.db.call(move |c| artists::merge_many(c, &i, &n)).await;
    let result = match result {
        // Back to the list with the same selection, to correct it.
        Err(DbError::Conflict(e)) => {
            let ids: String = ids.iter().map(|id| format!("&id={}", id.0)).collect();
            return Ok(back(
                &format!("/artists?name={}{ids}", encode(&name)),
                &format!("Not merged: {e}."),
            ));
        }
        r => r?,
    };
    let count = result.merged.len() + 1;
    for merged in result.merged {
        state.bus.publish(
            None,
            EventKind::ArtistMerged {
                artist_id: result.id,
                name: result.old_name.clone(),
                merged_id: merged.id,
                merged_name: merged.name,
                merged_external: merged.external.into(),
            },
        );
    }
    let renamed = result.old_name != result.name;
    if renamed {
        state.bus.publish(
            None,
            EventKind::ArtistRenamed {
                artist_id: result.id,
                name: result.name.clone(),
                old_name: result.old_name,
            },
        );
    }
    let library = library_videos(&state, result.id)
        .await?
        .into_iter()
        .filter(|v| renamed || result.moved.contains(v))
        .collect();
    let summary = refile(&state, library).await;
    Ok(back(
        &format!("/artists/{}", result.id.0),
        &format!("Merged {count} artists into {}. {summary}", result.name),
    ))
}

pub async fn delete(
    State(state): State<WebState>,
    Path(id): Path<i64>,
) -> Result<Response, WebError> {
    let artist_id = ArtistId(id);
    let event = state
        .db
        .call(move |c| {
            let event = EventKind::ArtistDeleted {
                artist_id,
                name: artists::get(c, artist_id)?.name,
                external: external_data::all(c, Entity::Artist(artist_id))?.into(),
            };
            artists::delete(c, artist_id)?;
            Ok(event)
        })
        .await?;
    state.bus.publish(None, event);
    Ok(back("/artists", "Artist deleted."))
}
