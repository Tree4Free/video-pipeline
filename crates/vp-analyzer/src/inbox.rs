//! Inbox scanning: finds files whose size and modification time stayed the same for the
//! stability period, and removes inbox subfolders that stayed empty.
//!
//! A file that is still being copied is never taken over, however long it stays unchanged:
//! empty files (a copy that has not written any data yet) and files that the macOS Finder marks
//! as "in use" while it copies them (Finder type `brok`, creator `MACS`, also visible on SMB
//! shares served by Samba with `vfs_fruit`).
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
    /// Still being written: empty, or marked busy by the Finder. Part of the snapshot so the
    /// stability period starts again once the copy is done.
    busy: bool,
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
                if snap.busy {
                    continue;
                }
                if now.duration_since(*since) >= stability {
                    let rel = path.strip_prefix(inbox).unwrap_or(path);
                    stable.push(InboxFile {
                        physical: path.clone(),
                        relpath: nfc(&rel.to_string_lossy().replace('\\', "/")),
                    });
                }
            }
            _ => {
                if snap.busy {
                    debug!(file = %path.display(), size = snap.size, "inbox file still being copied");
                }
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
            let size = meta.len();
            let busy = size == 0 || finder_busy(&path);
            files.insert(
                path,
                Snapshot {
                    size,
                    modified: meta.modified().ok(),
                    busy,
                },
            );
        }
    }
    has_entries
}

/// Extended attributes that hold the Finder info of a file: macOS itself, Samba `vfs_fruit`
/// with `fruit:metadata = stream` (stored by `streams_xattr`) and with
/// `fruit:metadata = netatalk`.
const FINDER_INFO_XATTRS: [&str; 3] = [
    "com.apple.FinderInfo",
    "user.DosStream.AFP_AfpInfo:$DATA",
    "user.org.netatalk.Metadata",
];

/// Whether the Finder marks the file as being copied. Unreadable attributes count as not busy.
fn finder_busy(path: &Path) -> bool {
    FINDER_INFO_XATTRS.iter().any(|name| {
        matches!(xattr::get(path, name), Ok(Some(value)) if finder_info_of(name, &value).is_some_and(is_busy))
    })
}

/// The 32 byte Finder info inside the value of one of [`FINDER_INFO_XATTRS`].
fn finder_info_of<'a>(name: &str, value: &'a [u8]) -> Option<&'a [u8]> {
    let start = match name {
        // AfpInfo: "AFP\0", version, file id, backup date, then the Finder info.
        n if n.starts_with("user.DosStream.AFP_AfpInfo") => {
            if !value.starts_with(b"AFP\0") {
                return None;
            }
            16
        }
        // AppleDouble header: magic, version, 16 bytes filler, entry count, entries of
        // (id, offset, length); entry 9 is the Finder info.
        "user.org.netatalk.Metadata" => {
            let be32 = |at: usize| -> Option<usize> {
                let b = value.get(at..at + 4)?;
                Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
            };
            if be32(0)? != 0x0005_1607 {
                return None;
            }
            let count = u16::from_be_bytes([*value.get(24)?, *value.get(25)?]) as usize;
            (0..count)
                .map(|i| 26 + i * 12)
                .find(|&e| be32(e) == Some(9))
                .and_then(|e| be32(e + 4))?
        }
        _ => 0,
    };
    value.get(start..start + 32)
}

/// Finder type `brok` and creator `MACS`: the Finder is copying the file.
fn is_busy(finder_info: &[u8]) -> bool {
    finder_info.starts_with(b"brokMACS")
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
    fn empty_files_are_never_stable() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        std::fs::write(inbox.join("copying.mp4"), b"").unwrap();
        let r = rules(&[]);
        let mut st = Stability::default();
        let t0 = Instant::now();
        let p = Duration::from_secs(30);
        assert!(scan(inbox, &r, &mut st, p, None, t0).is_empty());
        assert!(scan(inbox, &r, &mut st, p, None, t0 + Duration::from_secs(3600)).is_empty());
        // Once data arrives the stability period starts from that scan.
        std::fs::write(inbox.join("copying.mp4"), b"data").unwrap();
        let t1 = t0 + Duration::from_secs(3610);
        assert!(scan(inbox, &r, &mut st, p, None, t1).is_empty());
        assert!(scan(inbox, &r, &mut st, p, None, t1 + Duration::from_secs(20)).is_empty());
        assert_eq!(
            scan(inbox, &r, &mut st, p, None, t1 + Duration::from_secs(31)).len(),
            1
        );
    }

    fn finder_info(busy: bool) -> Vec<u8> {
        let mut info = if busy {
            b"brokMACS".to_vec()
        } else {
            b"MPG4TVOD".to_vec()
        };
        info.resize(32, 0);
        info
    }

    #[test]
    fn finder_busy_marker_in_every_layout() {
        for busy in [true, false] {
            let fi = finder_info(busy);
            // macOS
            let got = finder_info_of("com.apple.FinderInfo", &fi).unwrap();
            assert_eq!(is_busy(got), busy);
            // Samba streams_xattr (with its trailing NUL byte)
            let mut afp = b"AFP\0\0\x01\0\0\0\0\0\0\0\0\0\0".to_vec();
            afp.extend_from_slice(&fi);
            afp.extend_from_slice(&[0; 13]);
            let got = finder_info_of("user.DosStream.AFP_AfpInfo:$DATA", &afp).unwrap();
            assert_eq!(is_busy(got), busy);
            // netatalk AppleDouble: two entries, the Finder info second
            let mut ad = vec![0x00, 0x05, 0x16, 0x07, 0x00, 0x02, 0x00, 0x00];
            ad.extend_from_slice(&[0; 16]);
            ad.extend_from_slice(&2u16.to_be_bytes());
            for (id, offset, len) in [(2u32, 50u32, 0u32), (9, 50, 32)] {
                ad.extend_from_slice(&id.to_be_bytes());
                ad.extend_from_slice(&offset.to_be_bytes());
                ad.extend_from_slice(&len.to_be_bytes());
            }
            ad.extend_from_slice(&fi);
            let got = finder_info_of("user.org.netatalk.Metadata", &ad).unwrap();
            assert_eq!(is_busy(got), busy);
        }
        // Malformed values are ignored.
        assert!(finder_info_of("user.DosStream.AFP_AfpInfo:$DATA", b"xyz").is_none());
        assert!(finder_info_of("user.org.netatalk.Metadata", &[0; 40]).is_none());
        assert!(finder_info_of("com.apple.FinderInfo", b"brok").is_none());
    }

    #[test]
    fn finder_busy_files_wait_until_the_marker_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path();
        let file = inbox.join("a.mp4");
        std::fs::write(&file, b"data").unwrap();
        let mut afp = b"AFP\0\0\x01\0\0\0\0\0\0\0\0\0\0".to_vec();
        afp.extend_from_slice(&finder_info(true));
        if xattr::set(&file, "user.DosStream.AFP_AfpInfo:$DATA", &afp).is_err() {
            eprintln!("file system without user xattrs; skipped");
            return;
        }
        let r = rules(&[]);
        let mut st = Stability::default();
        let t0 = Instant::now();
        let p = Duration::from_secs(30);
        assert!(scan(inbox, &r, &mut st, p, None, t0).is_empty());
        assert!(scan(inbox, &r, &mut st, p, None, t0 + Duration::from_secs(600)).is_empty());
        xattr::remove(&file, "user.DosStream.AFP_AfpInfo:$DATA").unwrap();
        let t1 = t0 + Duration::from_secs(610);
        assert!(scan(inbox, &r, &mut st, p, None, t1).is_empty());
        assert_eq!(
            scan(inbox, &r, &mut st, p, None, t1 + Duration::from_secs(31)).len(),
            1
        );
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
