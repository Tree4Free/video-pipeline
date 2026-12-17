//! The artist list as a lookup index for the naming rules.

use super::normalize::nfc_collapse;
use vp_core::naming::{MatchConfig, fold};

/// A known artist with main name and aliases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artist {
    pub name: String,
    pub aliases: Vec<String>,
}

impl Artist {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            aliases: Vec::new(),
        }
    }

    pub fn with_aliases<I, S>(mut self, aliases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aliases.extend(aliases.into_iter().map(Into::into));
        self
    }
}

/// A lookup key: folded name (main name or alias) to main name.
#[derive(Debug, Clone)]
pub(crate) struct Key {
    pub folded: String,
    pub canonical: String,
}

/// Index over all known artists and aliases.
///
/// Keys are sorted by length, longest first, so the first match is
/// the longest ("Lena Muster Band" before "Lena Muster" before "Lena").
#[derive(Debug, Clone)]
pub struct ArtistIndex {
    cfg: MatchConfig,
    keys: Vec<Key>,
}

impl ArtistIndex {
    pub fn new(artists: &[Artist], cfg: MatchConfig) -> Self {
        let mut keys = Vec::new();
        for artist in artists {
            let canonical = nfc_collapse(&artist.name);
            if canonical.is_empty() {
                continue;
            }
            for name in std::iter::once(&artist.name).chain(&artist.aliases) {
                let folded = fold(&nfc_collapse(name), cfg);
                if !folded.is_empty() {
                    keys.push(Key {
                        folded,
                        canonical: canonical.clone(),
                    });
                }
            }
        }
        // Stable sort: with equal length the entry listed first wins.
        keys.sort_by_key(|k| std::cmp::Reverse(k.folded.len()));
        Self { cfg, keys }
    }

    pub fn match_config(&self) -> MatchConfig {
        self.cfg
    }

    /// Main name for an exactly matching name or alias.
    pub fn resolve(&self, name: &str) -> Option<&str> {
        let folded = fold(&nfc_collapse(name), self.cfg);
        self.keys
            .iter()
            .find(|k| k.folded == folded)
            .map(|k| k.canonical.as_str())
    }

    pub(crate) fn keys(&self) -> &[Key] {
        &self.keys
    }
}
