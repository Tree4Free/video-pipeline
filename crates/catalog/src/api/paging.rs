//! Cursor-Paging (OpenAPI: `limit` 1–500, opaker `cursor`, `next_cursor`).
//!
//! Der Cursor kodiert den Offset als `base64url("o:<offset>")` und ist für Clients opak.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;

use super::error::ApiError;
use super::query::QueryParams;
use crate::db::{Page, PageRequest};

pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 500;

#[derive(Debug, Clone, Default)]
pub struct PageParams {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

impl PageParams {
    pub fn from_query(q: &QueryParams) -> Result<Self, ApiError> {
        Ok(Self {
            limit: q.get_parsed("limit")?,
            cursor: q.get("cursor").map(str::to_owned),
        })
    }

    pub fn to_page_request(&self) -> Result<PageRequest, ApiError> {
        let limit = self.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(ApiError::bad_request(format!(
                "`limit` must be between 1 and {MAX_LIMIT}"
            )));
        }
        let offset = match &self.cursor {
            Some(c) => decode_cursor(c)?,
            None => 0,
        };
        Ok(PageRequest::new(limit, offset))
    }
}

pub fn encode_cursor(offset: u64) -> String {
    URL_SAFE_NO_PAD.encode(format!("o:{offset}"))
}

pub fn decode_cursor(cursor: &str) -> Result<u64, ApiError> {
    let invalid = || ApiError::bad_request("invalid `cursor`");
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
    let text = String::from_utf8(bytes).map_err(|_| invalid())?;
    text.strip_prefix("o:")
        .and_then(|n| n.parse().ok())
        .ok_or_else(invalid)
}

/// Cursor der Folgeseite oder `None` auf der letzten Seite.
pub fn next_cursor<T>(page: &Page<T>) -> Option<String> {
    let next = page.offset + page.items.len() as u64;
    (!page.items.is_empty() && next < page.total).then(|| encode_cursor(next))
}

/// Antwort-Hülle `Page` aus der OpenAPI-Datei.
#[derive(Debug, Serialize)]
pub struct ApiPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Wandelt eine DB-Seite um und mappt die Elemente.
pub fn api_page<T, U>(
    page: Page<T>,
    f: impl FnMut(T) -> Result<U, ApiError>,
) -> Result<ApiPage<U>, ApiError> {
    let next_cursor = next_cursor(&page);
    let total = page.total;
    let items = page
        .items
        .into_iter()
        .map(f)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ApiPage {
        items,
        next_cursor,
        total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(offset: u64, n: usize, total: u64) -> Page<u8> {
        Page {
            items: vec![0; n],
            total,
            limit: 10,
            offset,
        }
    }

    #[test]
    fn cursor_roundtrip() {
        assert_eq!(decode_cursor(&encode_cursor(120)).unwrap(), 120);
        assert!(decode_cursor("!!").is_err());
        assert!(decode_cursor(&URL_SAFE_NO_PAD.encode("x:1")).is_err());
        assert!(decode_cursor(&URL_SAFE_NO_PAD.encode("o:-1")).is_err());
    }

    #[test]
    fn next_cursor_none_on_last_page() {
        assert_eq!(
            decode_cursor(&next_cursor(&page(0, 10, 25)).unwrap()).unwrap(),
            10
        );
        assert!(next_cursor(&page(20, 5, 25)).is_none());
        assert!(next_cursor(&page(0, 0, 0)).is_none());
        assert!(next_cursor(&page(30, 0, 25)).is_none());
    }

    #[test]
    fn limit_bounds() {
        let p = |limit| PageParams {
            limit,
            cursor: None,
        };
        assert_eq!(p(None).to_page_request().unwrap().limit, 50);
        assert!(p(Some(0)).to_page_request().is_err());
        assert!(p(Some(501)).to_page_request().is_err());
        assert_eq!(p(Some(500)).to_page_request().unwrap().limit, 500);
    }
}
