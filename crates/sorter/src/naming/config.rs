//! Sorter-Konfiguration nach Design-Doc 7.3.
//!
//! Vorläufig handgeschrieben. Sobald die Konfigurationsschemas (Issue #2) in
//! `schemas/config/` liegen und Typen daraus generiert werden, wird dieses
//! Struct durch den generierten Typ ersetzt.

use serde::{Deserialize, Serialize};
use vp_common::naming::MatchConfig;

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
    /// Folder for videos filed manually without an artist (`vp.sort.assign` without `artist`).
    pub no_artist_dir: String,
    /// `false`: Videos ohne Künstler mit `SORT_NO_RULE` abweisen statt nach `unorganized_dir` (#196).
    pub unorganized_fallback: bool,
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
    /// Videos vor der Ablage verlustfrei nach MP4 umpacken (Design-Doc 7.5).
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
            auto_add_artists_from_separator: true,
            suggest_on_new_artist: true,
            collision: CollisionPolicy::Suffix,
            remux_to_mp4: true,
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

/// `collision`: derzeit nur Suffix ` (2)`, ` (3)` … (Design-Doc 7.2 Schritt 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionPolicy {
    Suffix,
}

impl From<&vp_common::generated::SorterConfig> for SorterConfig {
    /// Brücke vom generierten Konfigurationstyp (KV-Bucket `vp-config`) zur internen Darstellung.
    fn from(cfg: &vp_common::generated::SorterConfig) -> Self {
        let strings = |items: &mut dyn Iterator<Item = String>| items.collect::<Vec<_>>();
        Self {
            library_root: cfg.library_root.to_string(),
            letter_groups: strings(&mut cfg.letter_groups.iter().map(|g| g.to_string())),
            other_group: cfg.other_group.to_string(),
            ignore_leading_articles: if cfg.ignore_leading_articles {
                LeadingArticles::List(strings(
                    &mut cfg.leading_articles.iter().map(|a| a.to_string()),
                ))
            } else {
                LeadingArticles::Enabled(false)
            },
            separators: strings(&mut cfg.separators.iter().map(|s| s.to_string())),
            unorganized_dir: cfg.unorganized_dir.to_string(),
            no_artist_dir: cfg.no_artist_dir.to_string(),
            unorganized_fallback: cfg.unorganized_fallback,
            inbox_parent_folder_as_artist_hint: cfg.inbox_parent_folder_as_artist_hint,
            matching: cfg
                .match_
                .as_ref()
                .map(|m| MatchConfig {
                    case_insensitive: m.case_insensitive,
                    ignore_accents: m.ignore_accents,
                    word_boundary: m.word_boundary,
                })
                .unwrap_or_default(),
            auto_add_artists_from_separator: cfg.auto_add_artists_from_separator,
            suggest_on_new_artist: cfg.suggest_on_new_artist,
            collision: match cfg.collision {
                vp_common::generated::SorterConfigCollision::Suffix => CollisionPolicy::Suffix,
            },
            remux_to_mp4: cfg.remux_to_mp4,
        }
    }
}

#[cfg(test)]
mod bridge_tests {
    use super::*;
    use vp_common::generated::SorterConfig as Generated;

    #[test]
    fn generated_default_equals_local_default() {
        assert_eq!(
            SorterConfig::from(&Generated::default()),
            SorterConfig::default()
        );
    }

    #[test]
    fn maps_leading_articles_and_match() {
        let g: Generated = serde_json::from_value(serde_json::json!({
            "ignore_leading_articles": true,
            "leading_articles": ["The", "Les"],
            "match": { "case_insensitive": false, "ignore_accents": true, "word_boundary": false },
            "library_root": "lib",
            "inbox_parent_folder_as_artist_hint": true
        }))
        .unwrap();
        let c = SorterConfig::from(&g);
        assert_eq!(c.ignore_leading_articles.articles(), ["The", "Les"]);
        assert_eq!(
            c.matching,
            MatchConfig {
                case_insensitive: false,
                ignore_accents: true,
                word_boundary: false
            }
        );
        assert_eq!(c.library_root, "lib");
        assert!(c.inbox_parent_folder_as_artist_hint);
    }

    #[test]
    fn disabled_articles_ignore_the_list() {
        let g: Generated = serde_json::from_value(serde_json::json!({
            "ignore_leading_articles": false, "leading_articles": ["The"]
        }))
        .unwrap();
        assert!(
            SorterConfig::from(&g)
                .ignore_leading_articles
                .articles()
                .is_empty()
        );
    }
}
