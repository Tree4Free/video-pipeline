//! Dateinamen-Analyse des Sorters (Design-Doc 7.1, 7.2 Schritte 1–5).
//!
//! Reine Logik ohne I/O: aus Dateiname, optionalem Elternordner und
//! Künstlerliste wird Gruppe, Künstler und Titel abgeleitet und der logische
//! Zielpfad gebildet. Kollisionen (Schritt 6) und das Verschieben (Schritt 7)
//! erledigt der Aufrufer.

mod artists;
mod config;
mod group;
mod normalize;

pub use artists::{Artist, ArtistIndex};
pub use config::{CollisionPolicy, DEFAULT_ARTICLES, LeadingArticles, SorterConfig};
pub use group::letter_group;
pub use normalize::{normalize_file_name, strip_extension};
pub use vp_common::naming::{
    EMPTY_PLACEHOLDER, FORBIDDEN_CHARS, MAX_COMPONENT_BYTES, sanitize_component, sanitize_file_name,
};
pub use vp_common::naming::{MatchConfig, fold};

use normalize::{Folded, nfc_collapse};

/// Endung der Bibliotheksdateien (Design-Doc 6.5: MP4 als Standard-Container).
pub const LIBRARY_EXTENSION: &str = "mp4";

/// Eingabe der Analyse.
#[derive(Debug, Clone, Copy)]
pub struct NameInput<'a> {
    /// Dateiname des Originals (nur der letzte Pfadbestandteil, mit Endung).
    pub file_name: &'a str,
    /// Name des Elternordners in der Inbox, falls die Datei in einem Unterordner lag.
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

/// Welche Regel den Künstler bestimmt hat (`rule` in `vp.sort.completed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rule {
    /// Trennzeichen ` - ` / ` – ` / ` — ` (Schritt 2).
    Separator,
    /// Längster bekannter Künstler/Alias am Anfang (Schritt 3).
    ArtistList,
    /// Elternordner in der Inbox ist ein bekannter Künstler.
    ParentFolder,
    /// Manuelle Zuordnung (`vp.sort.assign`).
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

/// Ergebnis der Analyse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Einsortierbar nach `<Gruppe>/<Künstler>/<Titel>.mp4`.
    Sorted {
        group: String,
        /// Hauptname des Künstlers (Aliasse sind aufgelöst), NFC.
        artist: String,
        /// Titel, NFC.
        title: String,
        rule: Rule,
        /// Künstler ist nicht in der Künstlerliste (nur bei [`Rule::Separator`]).
        /// Bei `auto_add_artists_from_separator` nimmt der Aufrufer ihn auf.
        new_artist: bool,
    },
    /// Kein Künstler erkennbar → `_Unsortiert/<Originalname>.mp4`.
    Unorganized {
        /// Originalname ohne Endung, NFC, Leerraum bereinigt.
        name: String,
    },
}

impl Outcome {
    /// Logischer Zielpfad relativ zu `storage_root`, z. B.
    /// `library/jkl/Lena Muster/Sommerlied.mp4`. Alle Bestandteile sind
    /// bereinigt (siehe [`sanitize_component`]).
    pub fn target_path(&self, cfg: &SorterConfig) -> String {
        self.target_path_with_ext(cfg, LIBRARY_EXTENSION)
    }

    /// Wie [`target_path`](Self::target_path), aber mit anderer Endung (z. B. `mkv`
    /// beim MKV-Fallback, Design-Doc 6.5). Die Endung wird bereinigt.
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
                sanitize_file_name(title, extension)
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

/// Analysiert einen Dateinamen (Design-Doc 7.2 Schritte 1–4).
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
        None => Outcome::Unorganized {
            name: nfc_collapse(strip_extension(input.file_name)),
        },
    }
}

/// Ordnernamen wie Dateinamen normalisieren, aber ohne Endung zu entfernen.
fn normalize_file_name_keep_ext(folder: &str) -> String {
    nfc_collapse(&folder.replace('_', " "))
}

/// Schritt 2: Trennung am ersten Vorkommen eines Trennzeichens. Beide Seiten
/// müssen nicht leer sein.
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

/// Zeichen, die zwischen Künstler und Titel stehen dürfen und vom Titel
/// abgeschnitten werden.
fn is_title_lead(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | ',' | ';' | '.')
}

/// Schritt 3: längster bekannter Künstler/Alias, mit dem der Name an einer
/// Wortgrenze beginnt. Liefert Hauptname und Titel (Rest, nicht leer).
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
        // Der längste Treffer entscheidet. Bleibt kein Titel übrig (Name ist
        // nur der Künstler), wird nicht auf einen kürzeren Künstler ausgewichen.
        let title = rest.trim_start_matches(is_title_lead).trim_end();
        return (!title.is_empty()).then(|| (key.canonical.clone(), title.to_string()));
    }
    None
}

#[cfg(test)]
mod tests;
