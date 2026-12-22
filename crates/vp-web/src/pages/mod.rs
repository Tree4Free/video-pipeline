//! Page handlers.

pub mod artists;
pub mod compare;
pub mod dashboard;
pub mod duplicates;
pub mod extensions;
pub mod import;
pub mod rejects;
pub mod settings;
pub mod trash;
pub mod videos;
pub mod workers;

use askama::Template;
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::{WebError, WebState};

/// A navigation entry.
#[derive(Debug, Clone)]
pub struct NavItem {
    pub href: &'static str,
    pub label: &'static str,
    pub active: bool,
    /// Count next to the label; hidden when 0.
    pub badge: i64,
    /// The badge counts items waiting for the user, so it is highlighted.
    pub attention: bool,
}

/// What every page needs for the frame around its content.
#[derive(Debug, Clone)]
pub struct Layout {
    pub nav: Vec<NavItem>,
    pub version: &'static str,
    /// Cache-busting query value of the stylesheet link.
    pub css_version: &'static str,
    /// A message after a change, from the `msg` query parameter.
    pub notice: String,
}

impl Layout {
    pub async fn new(
        state: &WebState,
        active: &str,
        notice: Option<String>,
    ) -> Result<Self, WebError> {
        let (duplicates, unsorted, artists, rejects) = state
            .db
            .call(|c| {
                let count = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
                Ok((
                    count("SELECT COUNT(*) FROM videos WHERE status = 'DUPLICATE'")?,
                    count("SELECT COUNT(*) FROM videos WHERE status = 'UNORGANIZED'")?,
                    count("SELECT COUNT(*) FROM artists")?,
                    count("SELECT COUNT(*) FROM rejects WHERE status = 'OPEN'")?,
                ))
            })
            .await?;
        let items = [
            ("/", "Dashboard", 0),
            ("/videos", "Videos", 0),
            ("/duplicates", "Duplicates", duplicates),
            ("/unsorted", "Unsorted", unsorted),
            ("/artists", "Artists", artists),
            ("/rejects", "Rejects", rejects),
            ("/trash", "Trash", 0),
            ("/workers", "Hash workers", 0),
            ("/extensions", "Extensions", 0),
            ("/settings", "Settings", 0),
        ];
        Ok(Self {
            nav: items
                .into_iter()
                .map(|(href, label, badge)| NavItem {
                    href,
                    label,
                    active: href == active,
                    badge,
                    attention: href != "/artists",
                })
                .collect(),
            version: state.version,
            css_version: crate::assets::css_version(),
            notice: notice.unwrap_or_default(),
        })
    }
}

/// `?msg=` after a change.
#[derive(Debug, Default, Deserialize)]
pub struct Notice {
    pub msg: Option<String>,
}

/// Renders a template into a response.
pub fn render(t: &impl Template) -> Result<Response, WebError> {
    Ok(Html(t.render()?).into_response())
}

/// Redirect after a POST, with a message for the next page.
pub fn back(path: &str, msg: &str) -> Response {
    let sep = if path.contains('?') { '&' } else { '?' };
    Redirect::to(&format!("{path}{sep}msg={}", encode(msg))).into_response()
}

/// Percent-encodes a query value.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
