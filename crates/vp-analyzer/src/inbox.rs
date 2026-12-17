//! Inbox scanning: finds files whose size and modification time stayed the same for the
//! stability period, and removes inbox subfolders that stayed empty.
//!
//! The inbox is scanned by polling instead of file system notifications: it works the same on
//! local disks, ZFS and SMB shares, and a missed notification cannot leave a file behind.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use tracing::{debug, info, warn};
use vp_core::paths::{is_ignored_name, nfc};

use crate::settings::InboxSettings;

/// Environment variable with deployment-wide protected folders (comma or newline separated;
/// commas inside `{a,b}` stay part of the pattern, `\,` is a literal comma).
pub const PROTECTED_DIRS_ENV: &str = "VP_INBOX_PROTECTED_DIRS";

/// A file in the inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxFile {
    /// Path on disk (may be NFD when created over SMB from macOS).
    pub physical: PathBuf,
    /// Path below the inbox, `/` separated, NFC.
    pub relpath: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Snapshot {
    size: u64,
    modified: Option<SystemTime>,
}

/// Tracks files until they are stable.
#[derive(Debug, Default)]
pub struct Stability {
    seen: HashMap<PathBuf, (Snapshot, Instant)>,
    /// Empty folders and since when they are empty.
    empty_dirs: HashMap<PathBuf, Instant>,
}

/// Compiled ignore and protection rules.
#[derive(Debug)]
pub struct Rules {
    ignored_names: GlobSet,
    ignored_suffixes: Vec<String>,
    ignore_hidden: bool,
    protected: GlobSet,
}

impl Rules {
    /// Compiles the rules; invalid patterns are logged and skipped. `extra_protected` are the
    /// patterns from [`PROTECTED_DIRS_ENV`].
    pub fn new(settings: &InboxSettings, extra_protected: &[String]) -> Self {
        let mut names = GlobSetBuilder::new();
        for p in &settings.ignored_names {
            match Glob::new(p) {
                Ok(g) => {
                    names.add(g);
                }
                Err(e) => warn!(pattern = %p, error = %e, "invalid ignored name pattern skipped"),
            }
        }
        let mut protected = GlobSetBuilder::new();
        for p in settings.protected_dirs.iter().chain(extra_protected) {
            let p = nfc(p.trim().trim_matches('/'));
            if p.is_empty() {
                continue;
            }
            match GlobBuilder::new(&p)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
            {
                Ok(g) => {
                    protected.add(g);
                }
                Err(e) => {
                    warn!(pattern = %p, error = %e, "invalid protected inbox folder pattern skipped")
                }
            }
        }
        Self {
            ignored_names: names.build().unwrap_or_else(|_| GlobSet::empty()),
            ignored_suffixes: settings
                .ignored_suffixes
                .iter()
                .map(|s| s.to_lowercase())
                .collect(),
            ignore_hidden: settings.ignore_hidden_files,
            protected: protected.build().unwrap_or_else(|_| GlobSet::empty()),
        }
    }

    /// Whether a file name is skipped by the scan.
    pub fn is_ignored(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        (self.ignore_hidden && name.starts_with('.'))
            || self.ignored_suffixes.iter().any(|s| lower.ends_with(s))
            || self.ignored_names.is_match(name)
    }

    /// Whether an inbox subfolder (relative, `/` separated) must never be removed.
    pub fn is_protected(&self, relpath: &str) -> bool {
        let relpath = relpath.trim_matches('/');
        self.protected.is_match(relpath) || self.protected.is_match(nfc(relpath))
    }
}

/// Splits the value of [`PROTECTED_DIRS_ENV`].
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

/// One scan: returns the files that are stable now and removes folders that stayed empty for
/// `cleanup_after` (protected ones never; `None` = no cleanup).
pub fn scan(
    inbox: &Path,
    rules: &Rules,
    state: &mut Stability,
    stability: Duration,
    cleanup_after: Option<Duration>,
    now: Instant,
) -> Vec<InboxFile> {
    let mut stable = Vec::new();
    let mut present = HashMap::new();
    let mut empty = Vec::new();
    walk(inbox, rules, &mut present, &mut empty);

    for (path, snap) in &present {
        match state.seen.get(path) {
            Some((prev, since)) if prev == snap => {
                if now.duration_since(*since) >= stability {
                    let rel = path.strip_prefix(inbox).unwrap_or(path);
                    stable.push(InboxFile {
                        physical: path.clone(),
                        relpath: nfc(&rel.to_string_lossy().replace('\\', "/")),
                    });
                }
            }
            _ => {
                state.seen.insert(path.clone(), (*snap, now));
            }
        }
    }
    state.seen.retain(|p, _| present.contains_key(p));
    stable.sort_by(|a, b| a.relpath.cmp(&b.relpath));

    // Empty folder cleanup.
    let empty_now: std::collections::HashSet<PathBuf> = empty.into_iter().collect();
    state.empty_dirs.retain(|d, _| empty_now.contains(d));
    for d in &empty_now {
        state.empty_dirs.entry(d.clone()).or_insert(now);
    }
    if let Some(after) = cleanup_after {
        let due: Vec<PathBuf> = state
            .empty_dirs
            .iter()
            .filter(|(_, since)| now.duration_since(**since) >= after)
            .map(|(d, _)| d.clone())
            .collect();
        for dir in due {
            let rel = dir.strip_prefix(inbox).unwrap_or(&dir).to_string_lossy();
            if rules.is_protected(&rel) {
                continue;
            }
            // remove_dir only removes empty folders; a file that arrived meanwhile keeps it.
            match std::fs::remove_dir(&dir) {
                Ok(()) => {
                    info!(folder = %rel, "removed empty inbox folder");
                    state.empty_dirs.remove(&dir);
                }
                Err(e) => debug!(folder = %rel, error = %e, "empty inbox folder not removed"),
            }
        }
    }
    stable
}

/// Collects files (not ignored) and empty subfolders below `dir`. A folder that holds only
/// ignored files does not count as empty.
fn walk(
    dir: &Path,
    rules: &Rules,
    files: &mut HashMap<PathBuf, Snapshot>,
    empty: &mut Vec<PathBuf>,
) -> bool {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            warn!(folder = %dir.display(), error = %e, "cannot read inbox folder");
            return false;
        }
    };
    let mut has_entries = false;
    for entry in entries.flatten() {
        has_entries = true;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if is_ignored_name(&name) {
                continue;
            }
            if !walk(&path, rules, files, empty) {
                empty.push(path);
            }
        } else if meta.is_file() && !rules.is_ignored(&name) {
            files.insert(
                path,
                Snapshot {
                    size: meta.len(),
                    modified: meta.modified().ok(),
                },
            );
        }
    }
    has_entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(protected: &[&str]) -> Rules {
        let s = InboxSettings {
            protected_dirs: protected.iter().map(|s| s.to_string()).collect(),
            ..InboxSettings::default()
        };
        Rules::new(&s, &[])
    }

    #[test]
    fn stable_after_the_period_and_ignores_partial_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        std::fs::create_dir_all(inbox.join("Sub")).unwrap();
        std::fs::write(inbox.join("Sub/a.mp4"), b"1").unwrap();
        std::fs::write(inbox.join("b.mkv.part"), b"1").unwrap();
        std::fs::write(inbox.join(".DS_Store"), b"1").unwrap();
        let r = rules(&[]);
        let mut st = Stability::default();
        let t0 = Instant::now();
        let p = Duration::from_secs(30);
        assert!(scan(inbox, &r, &mut st, p, None, t0).is_empty());
        assert!(scan(inbox, &r, &mut st, p, None, t0 + Duration::from_secs(10)).is_empty());
        let got = scan(inbox, &r, &mut st, p, None, t0 + Duration::from_secs(31));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].relpath, "Sub/a.mp4");
        // A change restarts the period.
        std::fs::write(inbox.join("Sub/a.mp4"), b"12").unwrap();
        assert!(scan(inbox, &r, &mut st, p, None, t0 + Duration::from_secs(40)).is_empty());
    }

    #[test]
    fn cleanup_keeps_protected_folders() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        for d in ["Downloads", "Old/Empty", "Keep/incoming"] {
            std::fs::create_dir_all(inbox.join(d)).unwrap();
        }
        let r = rules(&["Downloads", "*/incoming"]);
        let mut st = Stability::default();
        let t0 = Instant::now();
        let p = Duration::from_secs(1);
        let after = Some(Duration::from_secs(60));
        scan(inbox, &r, &mut st, p, after, t0);
        scan(inbox, &r, &mut st, p, after, t0 + Duration::from_secs(61));
        assert!(inbox.join("Downloads").is_dir());
        assert!(inbox.join("Keep/incoming").is_dir());
        assert!(!inbox.join("Old/Empty").exists());
        // `Old` is empty from the next scan on and is removed after its own period.
        scan(inbox, &r, &mut st, p, after, t0 + Duration::from_secs(62));
        assert!(inbox.join("Old").is_dir());
        scan(inbox, &r, &mut st, p, after, t0 + Duration::from_secs(123));
        assert!(!inbox.join("Old").exists());
        assert!(inbox.join("Keep").is_dir());
    }

    #[test]
    fn split_list_keeps_alternations() {
        assert_eq!(
            split_list("a, b/{x,y}\nc\\,d"),
            vec!["a", "b/{x,y}", "c\\,d"]
        );
    }
}
