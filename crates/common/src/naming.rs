//! Shared name normalisation (Design-Doc 7.1, 7.2, 7.3).
//!
//! The sorter and the catalog must derive identical artist keys and letter groups, so the
//! pure logic lives here: [`fold`] (comparison key), [`MatchConfig`] and [`letter_group`].
//! Both configs can be built from the generated [`SorterConfig`].

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::generated::SorterConfig;

mod sanitize;

pub use sanitize::{
    EMPTY_PLACEHOLDER, FORBIDDEN_CHARS, FileNameError, MAX_COMPONENT_BYTES, REPLACEMENT,
    check_file_stem, sanitize_component, sanitize_file_name,
};

/// `match`: comparison rules for the artist list.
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

impl From<&SorterConfig> for MatchConfig {
    /// Missing `match` section → defaults.
    fn from(cfg: &SorterConfig) -> Self {
        cfg.match_.as_ref().map_or_else(Self::default, |m| Self {
            case_insensitive: m.case_insensitive,
            ignore_accents: m.ignore_accents,
            word_boundary: m.word_boundary,
        })
    }
}

/// Folds a single character for comparisons: optionally without accents
/// (NFD, combining marks removed; ß → ss) and lower-cased.
pub fn fold_char(c: char, cfg: MatchConfig, out: &mut String) {
    let mut push = |c: char| {
        if cfg.case_insensitive {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    };
    if cfg.ignore_accents {
        if c == 'ß' || c == 'ẞ' {
            push('s');
            push('s');
            return;
        }
        for d in std::iter::once(c).nfd() {
            if !is_combining_mark(d) {
                push(d);
            }
        }
    } else {
        push(c);
    }
}

/// Folds a text for comparisons (see [`fold_char`]).
pub fn fold(s: &str, cfg: MatchConfig) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfc() {
        fold_char(c, cfg, &mut out);
    }
    out
}

/// Rules for the letter group of an artist (Design-Doc 7.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupConfig {
    pub letter_groups: Vec<String>,
    pub other_group: String,
    /// Leading articles to ignore (empty = off).
    pub articles: Vec<String>,
}

impl Default for GroupConfig {
    fn default() -> Self {
        Self::from(&SorterConfig::default())
    }
}

impl From<&SorterConfig> for GroupConfig {
    /// Articles only count when `ignore_leading_articles` is set.
    fn from(cfg: &SorterConfig) -> Self {
        Self {
            letter_groups: cfg.letter_groups.iter().map(|g| (**g).clone()).collect(),
            other_group: (*cfg.other_group).clone(),
            articles: if cfg.ignore_leading_articles {
                cfg.leading_articles.iter().map(|a| (**a).clone()).collect()
            } else {
                Vec::new()
            },
        }
    }
}

/// Determines the letter group of an artist.
///
/// Umlauts and accents count as their base letter (Ä → a, É → e), ß as s. Names starting
/// with a digit, a special character or a letter outside all groups get `other_group`.
/// A leading article is optionally ignored.
pub fn letter_group(artist: &str, cfg: &GroupConfig) -> String {
    let name = strip_article(artist.trim(), &cfg.articles);
    let Some(first) = name.chars().next() else {
        return cfg.other_group.clone();
    };
    let base = match first {
        'ß' | 'ẞ' => 's',
        c => std::iter::once(c)
            .nfd()
            .find(|d| !is_combining_mark(*d))
            .unwrap_or(c),
    };
    let lower: String = base.to_lowercase().collect();
    let mut chars = lower.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && c.is_ascii_lowercase()
        && let Some(group) = cfg
            .letter_groups
            .iter()
            .find(|g| g.to_lowercase().contains(c))
    {
        return group.clone();
    }
    cfg.other_group.clone()
}

/// Strips a leading article („The Beispiels“ → „Beispiels“) if a name remains.
/// Case-insensitive; the article must be followed by whitespace.
pub fn strip_article<'a>(name: &'a str, articles: &[String]) -> &'a str {
    for article in articles {
        let article = article.trim();
        if article.is_empty() {
            continue;
        }
        if let Some(head) = name.get(..article.len())
            && head.to_lowercase() == article.to_lowercase()
        {
            let rest = &name[article.len()..];
            if rest.starts_with(char::is_whitespace) {
                let rest = rest.trim_start();
                if !rest.is_empty() {
                    return rest;
                }
            }
        }
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with_articles() -> GroupConfig {
        GroupConfig {
            articles: ["The", "Die"].map(String::from).to_vec(),
            ..GroupConfig::default()
        }
    }

    #[test]
    fn fold_defaults() {
        let d = MatchConfig::default();
        assert_eq!(fold("Ärzte Ünd ß", d), "arzte und ss");
        assert_eq!(fold("E\u{301}clair", d), "eclair");
    }

    #[test]
    fn fold_respects_config() {
        let strict = MatchConfig {
            case_insensitive: false,
            ignore_accents: false,
            word_boundary: true,
        };
        assert_eq!(fold("Ärzte", strict), "Ärzte");
        let accents_kept = MatchConfig {
            ignore_accents: false,
            ..MatchConfig::default()
        };
        assert_eq!(fold("Ärzte", accents_kept), "ärzte");
    }

    #[test]
    fn group_default_and_other() {
        let c = GroupConfig::default();
        assert_eq!(letter_group("Anna", &c), "abc");
        assert_eq!(letter_group("Ärzte", &c), "abc");
        assert_eq!(letter_group("ßeta", &c), "pqrs");
        assert_eq!(letter_group("1337", &c), "0-9");
        assert_eq!(letter_group("", &c), "0-9");
    }

    #[test]
    fn articles_only_when_configured() {
        assert_eq!(letter_group("The Beatles", &GroupConfig::default()), "tuv");
        let c = cfg_with_articles();
        assert_eq!(letter_group("The Beatles", &c), "abc");
        assert_eq!(letter_group("the beatles", &c), "abc");
        assert_eq!(letter_group("Theodor", &c), "tuv", "whole word only");
        assert_eq!(letter_group("The", &c), "tuv", "article alone stays");
    }

    #[test]
    fn from_generated_config() {
        let mut cfg = SorterConfig::default();
        assert_eq!(MatchConfig::from(&cfg), MatchConfig::default());
        assert!(GroupConfig::from(&cfg).articles.is_empty());
        cfg.ignore_leading_articles = true;
        cfg.match_ = Some(crate::generated::ArtistMatchConfig {
            ignore_accents: false,
            ..Default::default()
        });
        assert!(!MatchConfig::from(&cfg).ignore_accents);
        let g = GroupConfig::from(&cfg);
        assert!(g.articles.iter().any(|a| a == "The"));
        assert_eq!(g.other_group, "0-9");
    }
}
