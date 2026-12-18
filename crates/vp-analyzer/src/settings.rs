//! Analyzer settings, stored in the catalog under the key `analyzer`.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use vp_catalog::{DbError, settings};

use crate::quality::QualityConfig;

/// Settings key.
pub const KEY: &str = "analyzer";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AnalyzerSettings {
    pub inbox: InboxSettings,
    pub probe: ProbeSettings,
    pub quality: QualityConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InboxSettings {
    /// Accepted file extensions (lowercase, without dot); other files are rejected.
    pub extensions: Vec<String>,
    /// A file is taken over once its size and modification time did not change for this long
    /// (empty files and files the Finder is still copying never count as stable).
    pub stability_period_s: u64,
    /// The inbox is scanned this often.
    pub scan_interval_s: u64,
    /// Files ending with one of these are ignored (downloads in progress).
    pub ignored_suffixes: Vec<String>,
    /// File names matching one of these globs are ignored.
    pub ignored_names: Vec<String>,
    /// Ignore files whose name starts with a dot.
    pub ignore_hidden_files: bool,
    /// Inbox subfolders that have been empty this long are removed (`0` = never).
    pub cleanup_empty_dirs_after_s: u64,
    /// Globs of inbox subfolders that are never removed (relative to the inbox, `/` separated,
    /// case-sensitive), e.g. `Downloads`, `Downloads/*`, `Downloads/**`, `*/incoming`.
    pub protected_dirs: Vec<String>,
}

impl Default for InboxSettings {
    fn default() -> Self {
        Self {
            extensions: [
                "mp4", "m4v", "mkv", "mov", "avi", "webm", "wmv", "flv", "mpg", "mpeg", "ts",
                "m2ts", "mts", "3gp", "ogv", "vob",
            ]
            .map(String::from)
            .to_vec(),
            stability_period_s: 30,
            scan_interval_s: 10,
            ignored_suffixes: [".part", ".tmp", ".crdownload"].map(String::from).to_vec(),
            ignored_names: ["._*", ".DS_Store", "Thumbs.db", "desktop.ini"]
                .map(String::from)
                .to_vec(),
            ignore_hidden_files: true,
            cleanup_empty_dirs_after_s: 3600,
            protected_dirs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeSettings {
    /// Shorter videos are rejected (`TOO_SHORT`).
    pub min_duration_s: f64,
}

impl Default for ProbeSettings {
    fn default() -> Self {
        Self {
            min_duration_s: 10.0,
        }
    }
}

pub fn load(conn: &Connection) -> Result<AnalyzerSettings, DbError> {
    settings::get_or_default(conn, KEY)
}

pub fn save(conn: &Connection, value: &AnalyzerSettings) -> Result<(), DbError> {
    settings::set(conn, KEY, value)
}
