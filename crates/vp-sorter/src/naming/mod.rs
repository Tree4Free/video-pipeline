//! File name analysis of the sorter.
//!
//! Pure logic without I/O: derives group, artist and title from the file name, an optional
//! parent folder and the artist list, and builds the logical target path. Collisions and
//! the move itself are handled by the caller.

mod artists;
mod config;
mod group;
mod normalize;

pub use artists::{Artist, ArtistIndex};
pub use config::{CollisionPolicy, DEFAULT_ARTICLES, LeadingArticles, SorterConfig};
pub use group::letter_group;
pub use normalize::{normalize_file_name, strip_extension};
pub use vp_core::naming::{
    EMPTY_PLACEHOLDER, FORBIDDEN_CHARS, MAX_COMPONENT_BYTES, sanitize_component, sanitize_file_name,
};
pub use vp_core::naming::{MatchConfig, fold};

use normalize::{Folded, nfc_collapse};

/// Extension of library files (MP4 is the default container).
pub const LIBRARY_EXTENSION: &str = "mp4";

/// Input of the analysis.
#[derive(Debug, Clone, Copy)]
pub struct NameInput<'a> {
    /// File name of the original (only the last path component, with extension).
    pub file_name: &'a str,
    /// Name of the parent folder in the inbox, if the file was in a subfolder.
    pub parent_folder: Option<&'a str>,
}

impl<'a> NameInput<'a> {
    pub fn new(file_name: &'a str) -> Self {
        Self {
            file_name,
            parent_folder: None,
        }
    }

    pub fn with_parent(mut self, parent_folder: &'a str) -> Self {
        self.parent_folder = Some(parent_folder);
        self
    }
}

/// Which rule determined the artist (stored as `sort_rule`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rule {
    /// Separator ` - ` / ` – ` / ` — `.
    Separator,
    /// Longest known artist or alias at the start of the name.
    ArtistList,
    /// The parent folder in the inbox is a known artist.
    ParentFolder,
    /// Assigned manually in the UI.
    Manual,
}

impl Rule {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Separator => "separator",
            Self::ArtistList => "artist_list",
            Self::ParentFolder => "parent_folder",
            Self::Manual => "manual",
        }
    }
}

/// Result of the analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Can be filed as `<group>/<artist>/<artist> - <title>.mp4`.
    Sorted {
        group: String,
        /// Main name of the artist (aliases resolved), NFC.
        artist: String,
        /// Title, NFC.
        title: String,
        rule: Rule,
        /// The artist is not in the artist list (only with [`Rule::Separator`]).
        /// With `auto_add_artists_from_separator` the caller adds it, otherwise it files the
        /// video as unorganized and suggests the artist.
        new_artist: bool,
    },
    /// No artist found: `_Unsortiert/<original name>.mp4`.
    Unorganized {
        /// Original name without extension, NFC, whitespace cleaned up.
        name: String,
    },
}

impl Outcome {
    /// Logical target path relative to the storage root, e.g.
    /// `library/jkl/Lena Muster/Lena Muster - Sommerlied.mp4`. All components are
    /// sanitized (see [`sanitize_component`]).
    pub fn target_path(&self, cfg: &SorterConfig) -> String {
        self.target_path_with_ext(cfg, LIBRARY_EXTENSION)
    }

    /// Like [`target_path`](Self::target_path), but with another extension (e.g. `mkv`
    /// when the video cannot be remuxed). The extension is sanitized.
    pub fn target_path_with_ext(&self, cfg: &SorterConfig, extension: &str) -> String {
        let mut parts = vec![sanitize_component(&cfg.library_root, MAX_COMPONENT_BYTES)];
        let file = match self {
            Self::Sorted {
                group,
                artist,
                title,
                ..
            } => {
                parts.push(sanitize_component(group, MAX_COMPONENT_BYTES));
                parts.push(sanitize_component(artist, MAX_COMPONENT_BYTES));
                sorted_file_name(artist, title, extension, cfg)
            }
            Self::Unorganized { name } => {
                parts.push(sanitize_component(
                    &cfg.unorganized_dir,
                    MAX_COMPONENT_BYTES,
                ));
                sanitize_file_name(name, extension)
            }
        };
        parts.push(file);
        parts.join("/")
    }
}

/// Separator between artist and title in the names of library files.
const FILE_NAME_SEPARATOR: &str = " - ";

/// File name of a video with an artist: `<artist> - <title>.<ext>`, sanitized. A title that
/// already starts with the artist is not prefixed again.
pub fn sorted_file_name(artist: &str, title: &str, extension: &str, cfg: &SorterConfig) -> String {
    if strip_artist_prefix(title, artist, cfg).is_some() {
        return sanitize_file_name(title, extension);
    }
    sanitize_file_name(&format!("{artist}{FILE_NAME_SEPARATOR}{title}"), extension)
}

/// The title without a leading `<artist><separator>`; `None` if `name` does not start with the
/// artist (compared like the artist list) or no title is left.
pub fn strip_artist_prefix<'a>(name: &'a str, artist: &str, cfg: &SorterConfig) -> Option<&'a str> {
    let wanted = fold(artist.trim(), cfg.matching);
    cfg.separators
        .iter()
        .map(String::as_str)
        .chain([FILE_NAME_SEPARATOR])
        .filter(|sep| !sep.is_empty())
        .flat_map(|sep| name.match_indices(sep))
        .find(|(pos, _)| fold(name[..*pos].trim(), cfg.matching) == wanted)
        .map(|(pos, sep)| name[pos + sep.len()..].trim())
        .filter(|title| !title.is_empty())
}

/// Logical target path of a video filed manually without an artist:
/// `<library_root>/<no_artist_dir>/<title>.<ext>`, all components sanitized.
pub fn no_artist_path(cfg: &SorterConfig, title: &str, extension: &str) -> String {
    [
        sanitize_component(&cfg.library_root, MAX_COMPONENT_BYTES),
        sanitize_component(&cfg.no_artist_dir, MAX_COMPONENT_BYTES),
        sanitize_file_name(title, extension),
    ]
    .join("/")
}

/// Analyzes a file name: separator rule, artist list rule, parent folder hint.
pub fn analyze(input: NameInput<'_>, cfg: &SorterConfig, artists: &ArtistIndex) -> Outcome {
    let name = normalize_file_name(input.file_name);

    let found = split_at_separator(&name, &cfg.separators)
        .map(|(artist, title)| match artists.resolve(artist) {
            Some(known) => (known.to_string(), title.to_string(), Rule::Separator, false),
            None => (artist.to_string(), title.to_string(), Rule::Separator, true),
        })
        .or_else(|| {
            match_known_artist(&name, artists)
                .map(|(artist, title)| (artist, title, Rule::ArtistList, false))
        })
        .or_else(|| {
            if !cfg.inbox_parent_folder_as_artist_hint {
                return None;
            }
            let parent = normalize_file_name_keep_ext(input.parent_folder?);
            let artist = artists.resolve(&parent)?.to_string();
            Some((artist, name.clone(), Rule::ParentFolder, false))
        });

    match found {
        Some((artist, title, rule, new_artist)) => Outcome::Sorted {
            group: letter_group(&artist, cfg),
            artist,
            title,
            rule,
            new_artist,
        },
        None => unorganized(input.file_name),
    }
}

/// The outcome for a file that is filed under its original name, without an artist.
pub fn unorganized(file_name: &str) -> Outcome {
    Outcome::Unorganized {
        name: nfc_collapse(strip_extension(file_name)),
    }
}

/// Normalizes folder names like file names, but without removing an extension.
fn normalize_file_name_keep_ext(folder: &str) -> String {
    nfc_collapse(&folder.replace('_', " "))
}

/// Splits at the first occurrence of a separator. Both sides must be
/// non-empty.
fn split_at_separator<'a>(name: &'a str, separators: &[String]) -> Option<(&'a str, &'a str)> {
    let (pos, sep) = separators
        .iter()
        .filter(|s| !s.is_empty())
        .filter_map(|s| name.find(s.as_str()).map(|p| (p, s)))
        .min_by(|(pa, sa), (pb, sb)| pa.cmp(pb).then(sb.len().cmp(&sa.len())))?;
    let artist = name[..pos].trim();
    let title = name[pos + sep.len()..].trim();
    (!artist.is_empty() && !title.is_empty()).then_some((artist, title))
}

/// Characters allowed between artist and title; they are trimmed from the
/// title.
fn is_title_lead(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | ',' | ';' | '.')
}

/// Longest known artist or alias the name starts with at a word boundary.
/// Returns main name and title (the non-empty rest).
fn match_known_artist(name: &str, artists: &ArtistIndex) -> Option<(String, String)> {
    let cfg = artists.match_config();
    let folded = Folded::new(name, cfg);
    for key in artists.keys() {
        if !folded.text.starts_with(&key.folded) {
            continue;
        }
        let Some(end) = folded.original_end(key.folded.len()) else {
            continue;
        };
        let rest = &name[end..];
        if cfg.word_boundary && rest.chars().next().is_some_and(char::is_alphanumeric) {
            continue;
        }
        // The longest match decides. If no title is left (the name is only the
        // artist), a shorter artist is not tried.
        let title = rest.trim_start_matches(is_title_lead).trim_end();
        return (!title.is_empty()).then(|| (key.canonical.clone(), title.to_string()));
    }
    None
}

#[cfg(test)]
mod tests;
