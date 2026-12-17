//! Settings, edited as JSON per section and checked against the typed settings before they
//! are stored.

use askama::Template;
use axum::Form;
use axum::extract::{Extension, Path, Query, State};
use axum::response::Response;
use rusqlite::Connection;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use vp_catalog::DbError;

use super::import::{ImportRunner, ImportView};
use super::{Layout, Notice, back, render};
use crate::{WebError, WebState};

#[derive(Debug)]
pub struct Section {
    pub key: &'static str,
    pub title: &'static str,
    pub help: &'static str,
    pub json: String,
    pub rows: usize,
}

#[derive(Template)]
#[template(path = "settings.html")]
pub struct SettingsPage {
    pub layout: Layout,
    pub sections: Vec<Section>,
    pub library_import: ImportView,
}

const SECTIONS: [(&str, &str, &str); 4] = [
    (
        vp_analyzer::settings::KEY,
        "Inbox and probing",
        "Which files the inbox picks up, how long they must be stable, and the minimum length. \
         Quality weights decide which of two duplicates is better.",
    ),
    (
        vp_hasher::settings::KEY,
        "Hashing",
        "Leases, retries and frame thinning. Changing the profile makes every stored hash \
         incompatible: the whole library must be hashed again.",
    ),
    (
        vp_matcher::settings::KEY,
        "Duplicate detection",
        "Distance and coverage thresholds. They apply to new matches; the index is rebuilt \
         on restart.",
    ),
    (
        vp_sorter::settings::KEY,
        "Naming and filing",
        "How file names are split into artist and title, and how videos are remuxed to MP4.",
    ),
];

fn pretty(conn: &Connection, key: &str) -> Result<String, DbError> {
    let value = match key {
        vp_analyzer::settings::KEY => serde_json::to_value(vp_analyzer::settings::load(conn)?),
        vp_hasher::settings::KEY => serde_json::to_value(vp_hasher::settings::load(conn)?),
        vp_matcher::settings::KEY => serde_json::to_value(vp_matcher::settings::load(conn)?),
        vp_sorter::settings::KEY => serde_json::to_value(vp_sorter::settings::load(conn)?),
        other => return Err(DbError::NotFound(format!("settings {other}"))),
    };
    Ok(serde_json::to_string_pretty(&value?)?)
}

pub async fn page(
    State(state): State<WebState>,
    Extension(runner): Extension<ImportRunner>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/settings", n.msg).await?;
    let sections = state
        .db
        .call(|c| {
            SECTIONS
                .iter()
                .map(|(key, title, help)| {
                    let json = pretty(c, key)?;
                    Ok(Section {
                        key,
                        title,
                        help,
                        rows: json.lines().count().clamp(4, 40),
                        json,
                    })
                })
                .collect::<Result<Vec<_>, DbError>>()
        })
        .await?;
    render(&SettingsPage {
        layout,
        sections,
        library_import: runner.view(),
    })
}

#[derive(Debug, Deserialize)]
pub struct SaveForm {
    pub json: String,
}

/// Parses into the typed settings, so unknown or malformed values are refused, and stores the
/// normalized form.
fn parse<T: DeserializeOwned + serde::Serialize>(
    json: &str,
) -> Result<serde_json::Value, WebError> {
    let typed: T = serde_json::from_str(json)?;
    Ok(serde_json::to_value(typed)?)
}

pub async fn save(
    State(state): State<WebState>,
    Path(key): Path<String>,
    Form(form): Form<SaveForm>,
) -> Result<Response, WebError> {
    let value = match key.as_str() {
        vp_analyzer::settings::KEY => parse::<vp_analyzer::settings::AnalyzerSettings>(&form.json)?,
        vp_hasher::settings::KEY => parse::<vp_hasher::HashSettings>(&form.json)?,
        vp_matcher::settings::KEY => parse::<vp_matcher::settings::MatchSettings>(&form.json)?,
        vp_sorter::settings::KEY => parse::<vp_sorter::settings::SorterConfig>(&form.json)?,
        other => return Err(WebError::NotFound(format!("settings {other}"))),
    };
    let k = key.clone();
    state
        .db
        .call(move |c| vp_catalog::settings::set(c, &k, &value))
        .await?;
    tracing::info!(key = %key, "settings changed in the web UI");
    Ok(back("/settings", &format!("Saved the {key} settings.")))
}
