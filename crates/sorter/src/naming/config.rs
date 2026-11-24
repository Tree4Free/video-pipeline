//! Sorter-Konfiguration nach Design-Doc 7.3.
//!
//! Vorläufig handgeschrieben. Sobald die Konfigurationsschemas (Issue #2) in
//! `schemas/config/` liegen und Typen daraus generiert werden, wird dieses
//! Struct durch den generierten Typ ersetzt.

use serde::{Deserialize, Serialize};

/// Artikel, die bei `ignore_leading_articles: true` ignoriert werden.
pub const DEFAULT_ARTICLES: [&str; 4] = ["The", "Die", "Der", "Das"];

/// Abschnitt `sorter` der Konfiguration (Design-Doc 7.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SorterConfig {
    /// Wurzel der Bibliothek, relativ zu `storage_root`.
    pub library_root: String,
    /// Buchstabengruppen, z. B. Telefontastatur `abc`, `def`, …
    pub letter_groups: Vec<String>,
    /// Gruppe für Künstler, die mit Ziffer oder Sonderzeichen beginnen.
    pub other_group: String,
    /// Führende Artikel bei der Gruppenbestimmung ignorieren.
    pub ignore_leading_articles: LeadingArticles,
    /// Trennzeichen zwischen Künstler und Titel.
    pub separators: Vec<String>,
    /// Ordner für nicht zuordenbare Videos, neben den Gruppen.
    pub unorganized_dir: String,
    /// Name des Elternordners in der Inbox als Künstler-Hinweis nutzen.
    pub inbox_parent_folder_as_artist_hint: bool,
    /// Vergleichsregeln der Künstlerlisten-Regel.
    #[serde(rename = "match")]
    pub matching: MatchConfig,
    /// Über die Trennzeichen-Regel gefundene Künstler automatisch aufnehmen.
    pub auto_add_artists_from_separator: bool,
    /// Bei neuem Künstler Vorschläge für `_Unsortiert` erzeugen.
    pub suggest_on_new_artist: bool,
    /// Verhalten bei Namenskollision am Ziel.
    pub collision: CollisionPolicy,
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
            inbox_parent_folder_as_artist_hint: false,
            matching: MatchConfig::default(),
            auto_add_artists_from_separator: true,
            suggest_on_new_artist: true,
            collision: CollisionPolicy::Suffix,
        }
    }
}

/// `ignore_leading_articles`: `false`, `true` (Standardliste) oder eine eigene Liste.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LeadingArticles {
    Enabled(bool),
    List(Vec<String>),
}

impl LeadingArticles {
    /// Die tatsächlich zu ignorierenden Artikel (leer = aus).
    pub fn articles(&self) -> Vec<String> {
        match self {
            Self::Enabled(false) => Vec::new(),
            Self::Enabled(true) => DEFAULT_ARTICLES.map(String::from).to_vec(),
            Self::List(list) => list.clone(),
        }
    }
}

/// `match`: Vergleichsregeln für die Künstlerliste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchConfig {
    pub case_insensitive: bool,
    pub ignore_accents: bool,
    pub word_boundary: bool,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            case_insensitive: true,
            ignore_accents: true,
            word_boundary: true,
        }
    }
}

/// `collision`: derzeit nur Suffix ` (2)`, ` (3)` … (Design-Doc 7.2 Schritt 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionPolicy {
    Suffix,
}
