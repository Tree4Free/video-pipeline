//! Inbox subfolders that the empty-folder cleanup never removes (design doc 5.1).
//!
//! Patterns are globs relative to the inbox (`/` as separator, `*`/`?` stay within one path
//! segment, `**` spans several). They come from two sources that are combined: the
//! deployment (`VP_INBOX_PROTECTED_DIRS`, fixed for the process lifetime) and the config
//! value `analyzer.inbox.protected_dirs` (live, replaced on every config change).
//!
//! [`ProtectedDirs`] is a cheap, cloneable handle: the service updates it, the watcher thread
//! reads it during cleanup.

use std::sync::{Arc, RwLock};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use tracing::{info, warn};

/// Environment variable with deployment-wide protected folders (comma or newline separated).
pub const ENV_VAR: &str = "VP_INBOX_PROTECTED_DIRS";

/// Shared, live-updatable set of protected folder patterns.
#[derive(Debug, Clone, Default)]
pub struct ProtectedDirs {
    inner: Arc<RwLock<Matcher>>,
}

#[derive(Debug, Default)]
struct Matcher {
    fixed: Vec<String>,
    configured: Vec<String>,
    set: GlobSet,
}

impl ProtectedDirs {
    /// Handle with fixed patterns (from the deployment) and no configured ones yet.
    pub fn new(fixed: Vec<String>) -> Self {
        let dirs = Self::default();
        {
            let mut m = dirs.write();
            m.fixed = normalize_all(fixed);
            m.rebuild();
        }
        dirs
    }

    /// Handle with fixed patterns parsed from [`ENV_VAR`] (empty when unset).
    pub fn from_env() -> Self {
        Self::new(std::env::var(ENV_VAR).map_or_else(|_| Vec::new(), |v| split_list(&v)))
    }

    /// Replaces the configured patterns; the fixed ones stay.
    pub fn set_configured<I, S>(&self, patterns: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let configured = normalize_all(patterns.into_iter().map(|p| p.as_ref().to_owned()));
        let mut m = self.write();
        if m.configured == configured {
            return;
        }
        m.configured = configured;
        m.rebuild();
    }

    /// All active patterns (fixed first), as normalized.
    pub fn patterns(&self) -> Vec<String> {
        let m = self.read();
        m.fixed.iter().chain(&m.configured).cloned().collect()
    }

    /// `true` if the folder at `relpath` (relative to the inbox, `/`-separated) is protected.
    /// Both the raw form and its NFC form are checked, since folders created via SMB from
    /// macOS can be NFD on disk while patterns are typed in NFC.
    pub fn is_protected(&self, relpath: &str) -> bool {
        let m = self.read();
        if m.set.is_empty() {
            return false;
        }
        let relpath = relpath.trim_matches('/');
        m.set.is_match(relpath)
            || (!vp_common::paths::is_nfc(relpath)
                && m.set.is_match(vp_common::paths::nfc(relpath)))
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Matcher> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Matcher> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }
}

impl Matcher {
    fn rebuild(&mut self) {
        let mut builder = GlobSetBuilder::new();
        let mut active = Vec::new();
        for pattern in self.fixed.iter().chain(&self.configured) {
            match GlobBuilder::new(pattern)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
            {
                Ok(glob) => {
                    builder.add(glob);
                    active.push(pattern.as_str());
                }
                Err(err) => {
                    warn!(%pattern, error = %err, "invalid protected inbox folder pattern ignored")
                }
            }
        }
        self.set = builder.build().unwrap_or_else(|err| {
            warn!(error = %err, "protected inbox folder patterns could not be compiled");
            GlobSet::empty()
        });
        info!(patterns = ?active, "protected inbox folders");
    }
}

/// Trims whitespace and surrounding `/`, drops empty entries and duplicates, NFC-normalizes.
fn normalize_all(patterns: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in patterns {
        let p = vp_common::paths::nfc(p.trim().trim_matches('/'));
        if !p.is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Splits an environment value at newlines and at commas outside `{…}` alternations, so
/// `a,b/{x,y}` yields `a` and `b/{x,y}`. A comma inside a folder name can be written as `\,`.
pub fn split_list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                current.push(c);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '{' => {
                depth += 1;
                current.push(c);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' if depth == 0 => items.push(std::mem::take(&mut current)),
            '\n' | '\r' => {
                depth = 0;
                items.push(std::mem::take(&mut current));
            }
            _ => current.push(c),
        }
    }
    items.push(current);
    items
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_pattern_protects_only_that_folder() {
        let dirs = ProtectedDirs::new(vec!["Downloads/Movies".into()]);
        assert!(dirs.is_protected("Downloads/Movies"));
        assert!(!dirs.is_protected("Downloads"));
        assert!(!dirs.is_protected("Downloads/Movies/Extra"));
        assert!(!dirs.is_protected("downloads/movies"));
    }

    #[test]
    fn star_stays_within_one_level_and_double_star_spans_levels() {
        let dirs = ProtectedDirs::new(vec!["Downloads/*".into(), "Sync/**".into()]);
        assert!(dirs.is_protected("Downloads/Movies"));
        assert!(!dirs.is_protected("Downloads/Movies/Extra"));
        assert!(dirs.is_protected("Sync/a"));
        assert!(dirs.is_protected("Sync/a/b/c"));
        assert!(!dirs.is_protected("Sync"));
    }

    #[test]
    fn patterns_are_normalized() {
        let dirs = ProtectedDirs::new(vec![" /Downloads/ ".into(), "".into(), "Downloads".into()]);
        assert_eq!(dirs.patterns(), ["Downloads"]);
        assert!(dirs.is_protected("Downloads"));
        assert!(dirs.is_protected("/Downloads/"));
    }

    #[test]
    fn nfd_folder_matches_nfc_pattern() {
        let dirs = ProtectedDirs::new(vec!["Mädchen".into()]);
        assert!(dirs.is_protected("Mädchen"));
        assert!(dirs.is_protected("Ma\u{308}dchen"));
    }

    #[test]
    fn configured_patterns_are_combined_with_fixed_ones_and_replaced_live() {
        let dirs = ProtectedDirs::new(vec!["Fixed".into()]);
        let watcher_side = dirs.clone();
        dirs.set_configured(["Live"]);
        assert!(watcher_side.is_protected("Fixed"));
        assert!(watcher_side.is_protected("Live"));
        dirs.set_configured(Vec::<String>::new());
        assert!(watcher_side.is_protected("Fixed"));
        assert!(!watcher_side.is_protected("Live"));
    }

    #[test]
    fn invalid_pattern_is_skipped_and_the_rest_still_applies() {
        let dirs = ProtectedDirs::new(vec!["Broken/[".into(), "Ok".into()]);
        assert!(dirs.is_protected("Ok"));
        assert!(!dirs.is_protected("Broken/["));
    }

    #[test]
    fn empty_set_protects_nothing() {
        assert!(!ProtectedDirs::default().is_protected("anything"));
    }

    #[test]
    fn env_list_is_split_at_commas_outside_braces_and_at_newlines() {
        assert_eq!(
            split_list("Downloads/*, Sync/{a,b}\nother\\,name,,  "),
            ["Downloads/*", "Sync/{a,b}", "other\\,name"]
        );
        assert!(split_list("").is_empty());
    }

    #[test]
    fn escaped_comma_matches_literal_comma_in_folder_name() {
        let dirs = ProtectedDirs::new(split_list("a\\,b"));
        assert!(dirs.is_protected("a,b"));
    }
}
