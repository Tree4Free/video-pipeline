//! Matching settings, stored in the catalog under the key `matcher`.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use vp_catalog::{DbError, settings};

use crate::index::IndexSpec;
use crate::matcher::Thresholds;

/// Settings key.
pub const KEY: &str = "matcher";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchSettings {
    /// Thresholds; changes apply to the next match without a rebuild.
    pub thresholds: Thresholds,
    /// FAISS index type; a change applies at the next start (the index is rebuilt then).
    pub index: IndexSpec,
    /// The index is compacted when this share of its entries belongs to removed videos.
    pub compact_ratio: f64,
}

impl Default for MatchSettings {
    fn default() -> Self {
        Self {
            thresholds: Thresholds::default(),
            index: IndexSpec::default(),
            compact_ratio: 0.25,
        }
    }
}

pub fn load(conn: &Connection) -> Result<MatchSettings, DbError> {
    settings::get_or_default(conn, KEY)
}

pub fn save(conn: &Connection, value: &MatchSettings) -> Result<(), DbError> {
    settings::set(conn, KEY, value)
}
