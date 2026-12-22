//! Sorter settings.

use serde::{Deserialize, Serialize};
use vp_core::naming::MatchConfig;

/// Articles ignored with `ignore_leading_articles: true`.
pub const DEFAULT_ARTICLES: [&str; 4] = ["The", "Die", "Der", "Das"];

/// Sorter settings, stored in the catalog under the key `sorter`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SorterConfig {
    /// Root of the library, relative to the storage root.
    pub library_root: String,
    /// Letter groups, e.g. phone keypad `abc`, `def`, ...
    pub letter_groups: Vec<String>,
    /// Group for artists starting with a digit or another character.
    pub other_group: String,
    /// Ignore leading articles when choosing the group.
    pub ignore_leading_articles: LeadingArticles,
    /// Separators between artist and title.
    pub separators: Vec<String>,
    /// Folder for videos without a recognizable artist, next to the groups.
    pub unorganized_dir: String,
    /// Folder for videos filed manually without an artist.
    pub no_artist_dir: String,
    /// `false`: reject videos without an artist instead of filing them into `unorganized_dir`.
    pub unorganized_fallback: bool,
    /// Use the name of the parent folder in the inbox as an artist hint.
    pub inbox_parent_folder_as_artist_hint: bool,
    /// Comparison rules of the artist list rule.
    #[serde(rename = "match")]
    pub matching: MatchConfig,
    /// Add artists found by the separator rule automatically. `false`: only known artists are
    /// assigned; a video of an unknown artist goes to `unorganized_dir` with a suggestion.
    pub auto_add_artists_from_separator: bool,
    /// Suggest unorganized videos for a newly added artist.
    pub suggest_on_new_artist: bool,
    /// What to do when the target name exists.
    pub collision: CollisionPolicy,
    /// Losslessly remux videos to MP4 before filing them.
    pub remux_to_mp4: bool,
}

impl Default for SorterConfig {
    fn default() -> Self {
        Self {
            library_root: "library".into(),
            letter_groups: ["abc", "def", "ghi", "jkl", "mno", "pqrs", "tuv", "wxyz"]
                .map(String::from)
                .to_vec(),
            other_group: "0-9".into(),
            ignore_leading_articles: LeadingArticles::Enabled(false),
            separators: [" - ", " – ", " — "].map(String::from).to_vec(),
            unorganized_dir: "_Unsortiert".into(),
            no_artist_dir: "_Ohne Künstler".into(),
            unorganized_fallback: true,
            inbox_parent_folder_as_artist_hint: false,
            matching: MatchConfig::default(),
            auto_add_artists_from_separator: false,
            suggest_on_new_artist: true,
            collision: CollisionPolicy::Suffix,
            remux_to_mp4: true,
        }
    }
}

/// `ignore_leading_articles`: `false`, `true` (default list) or an own list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LeadingArticles {
    Enabled(bool),
    List(Vec<String>),
}

impl LeadingArticles {
    /// The articles to ignore (empty = off).
    pub fn articles(&self) -> Vec<String> {
        match self {
            Self::Enabled(false) => Vec::new(),
            Self::Enabled(true) => DEFAULT_ARTICLES.map(String::from).to_vec(),
            Self::List(list) => list.clone(),
        }
    }
}

/// `collision`: currently only the suffix ` (2)`, ` (3)`, ...
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionPolicy {
    Suffix,
}
