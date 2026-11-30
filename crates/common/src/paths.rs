//! Abbildung logischer Pfade (relativ zu `storage_root`) auf physische Pfade (Design-Doc 3.3).
//!
//! Logische Pfade verwenden `/` als Trenner, sind nie absolut und in NFC normalisiert.

use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::generated::LogicalPath;

/// Fehler bei der Pfad-Abbildung.
#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("path is absolute")]
    Absolute,
    #[error("path contains a `..` segment")]
    ParentDir,
    #[error("path is empty")]
    Empty,
    #[error("invalid path component: {0:?}")]
    InvalidComponent(String),
    #[error("path segment is not NFC-normalized: {0:?}")]
    NotNfc(String),
    #[error("path is outside the storage root: {}", .0.display())]
    OutsideRoot(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Wird der Name ignoriert (nie gemeldet, nie als Reject behandelt)?
///
/// Ignoriert werden alle versteckten Dateien (also auch `._*` und `.DS_Store`),
/// `Thumbs.db`, `desktop.ini` sowie unfertige Kopien mit `.part`/`.tmp`. Gemeinsame Regel von
/// Analyzer (Inbox-Watcher) und Sorter (Vorlauf), damit beide dieselben Dateien sehen.
pub fn is_ignored_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower.ends_with(".part")
        || lower.ends_with(".tmp")
}

/// Normalisiert nach Unicode NFC.
pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Ist `s` bereits NFC?
pub fn is_nfc(s: &str) -> bool {
    unicode_normalization::is_nfc(s)
}

/// Prüft die Regeln für logische Pfade (siehe `schemas/defs/logical-path.schema.json`
/// plus NFC-Pflicht je Segment).
pub fn validate_logical(s: &str) -> Result<(), PathError> {
    if s.is_empty() {
        return Err(PathError::Empty);
    }
    let bytes = s.as_bytes();
    if s.starts_with('/') || s.starts_with('\\') || (bytes.len() >= 2 && bytes[1] == b':') {
        return Err(PathError::Absolute);
    }
    for seg in s.split('/') {
        match seg {
            "" | "." => return Err(PathError::InvalidComponent(seg.to_owned())),
            ".." => return Err(PathError::ParentDir),
            _ => {}
        }
        if seg.contains(['\0', '\\']) {
            return Err(PathError::InvalidComponent(seg.to_owned()));
        }
        if !is_nfc(seg) {
            return Err(PathError::NotNfc(seg.to_owned()));
        }
    }
    LogicalPath::try_from(s).map_err(|e| PathError::InvalidComponent(e.to_string()))?;
    Ok(())
}

/// Wurzel des Speichers (`/data` im Container, z. B. `/Volumes/videos` auf dem Mac).
#[derive(Debug, Clone)]
pub struct StorageRoot {
    root: PathBuf,
}

impl StorageRoot {
    /// `root` muss absolut sein und existieren; wird kanonisiert.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, PathError> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(PathError::Absolute);
        }
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Reine Abbildung ohne Dateisystemzugriff.
    pub fn to_physical(&self, logical: &str) -> Result<PathBuf, PathError> {
        validate_logical(logical)?;
        Ok(logical
            .split('/')
            .fold(self.root.clone(), |p, seg| p.join(seg)))
    }

    /// Physischer Pfad → logischer Pfad. Der Pfad muss komponentenweise unter der Wurzel liegen.
    pub fn to_logical(&self, physical: &Path) -> Result<LogicalPath, PathError> {
        let rest = physical
            .strip_prefix(&self.root)
            .map_err(|_| PathError::OutsideRoot(physical.to_owned()))?;
        let mut segs = Vec::new();
        for c in rest.components() {
            match c {
                Component::Normal(s) => segs.push(
                    s.to_str()
                        .ok_or_else(|| {
                            PathError::InvalidComponent(s.to_string_lossy().into_owned())
                        })?
                        .to_owned(),
                ),
                Component::ParentDir => return Err(PathError::ParentDir),
                _ => return Err(PathError::OutsideRoot(physical.to_owned())),
            }
        }
        let joined = segs.join("/");
        validate_logical(&joined)?;
        LogicalPath::try_from(joined.as_str())
            .map_err(|e| PathError::InvalidComponent(e.to_string()))
    }

    /// Wie [`to_physical`](Self::to_physical), kanonisiert aber und prüft, dass das (existierende)
    /// Ziel nach Auflösung von Symlinks noch innerhalb der Wurzel liegt.
    pub fn resolve_existing(&self, logical: &str) -> Result<PathBuf, PathError> {
        let canon = self.to_physical(logical)?.canonicalize()?;
        if canon.starts_with(&self.root) {
            Ok(canon)
        } else {
            Err(PathError::OutsideRoot(canon))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, StorageRoot) {
        let dir = tempfile::tempdir().unwrap();
        let r = StorageRoot::new(dir.path()).unwrap();
        (dir, r)
    }

    #[test]
    fn rejects_parent_dir() {
        assert!(matches!(
            validate_logical("../x"),
            Err(PathError::ParentDir)
        ));
        assert!(matches!(
            validate_logical("a/../../x"),
            Err(PathError::ParentDir)
        ));
    }

    #[test]
    fn rejects_absolute_unix_and_windows() {
        for p in ["/etc/passwd", "C:/x", "\\\\server\\x", "\\x"] {
            assert!(
                matches!(validate_logical(p), Err(PathError::Absolute)),
                "{p}"
            );
        }
    }

    #[test]
    fn rejects_empty_and_dot_segments() {
        assert!(matches!(validate_logical(""), Err(PathError::Empty)));
        for p in ["a//b", "a/./b", "a/", "."] {
            assert!(
                matches!(validate_logical(p), Err(PathError::InvalidComponent(_))),
                "{p}"
            );
        }
    }

    #[test]
    fn rejects_nul_and_backslash() {
        for p in ["a\0b", "a\\b"] {
            assert!(
                matches!(validate_logical(p), Err(PathError::InvalidComponent(_))),
                "{p:?}"
            );
        }
    }

    #[test]
    fn rejects_nfd_segment() {
        assert!(matches!(
            validate_logical("Mu\u{0308}ller/a.mp4"),
            Err(PathError::NotNfc(_))
        ));
    }

    #[test]
    fn accepts_nfc_umlaut() {
        validate_logical("M\u{00fc}ller/Mein Video-1.mp4").unwrap();
    }

    #[test]
    fn nfc_normalizes() {
        assert_eq!(nfc("Mu\u{0308}ller"), "M\u{00fc}ller");
        assert!(is_nfc("M\u{00fc}ller"));
        assert!(!is_nfc("Mu\u{0308}ller"));
    }

    #[test]
    fn roundtrip_logical_physical() {
        let (_d, r) = root();
        let logical = "artists/M\u{00fc}ller/Mein Video-1.mp4";
        let phys = r.to_physical(logical).unwrap();
        assert!(phys.starts_with(r.root()));
        assert_eq!(&*r.to_logical(&phys).unwrap(), logical);
    }

    #[test]
    fn to_logical_outside_root() {
        let (_d, r) = root();
        assert!(matches!(
            r.to_logical(Path::new("/etc/passwd")),
            Err(PathError::OutsideRoot(_))
        ));
        assert!(matches!(r.to_logical(r.root()), Err(PathError::Empty)));
    }

    #[test]
    fn to_logical_sibling_prefix_is_outside() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let data2 = dir.path().join("data2");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&data2).unwrap();
        let r = StorageRoot::new(&data).unwrap();
        assert!(matches!(
            r.to_logical(&r.root().with_file_name("data2").join("x.mp4")),
            Err(PathError::OutsideRoot(_))
        ));
    }

    #[test]
    fn new_requires_absolute_existing_root() {
        assert!(matches!(
            StorageRoot::new("relative"),
            Err(PathError::Absolute)
        ));
        assert!(matches!(
            StorageRoot::new("/nonexistent-vp-root"),
            Err(PathError::Io(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_existing_detects_symlink_escape() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.mp4"), b"x").unwrap();
        let (_d, r) = root();
        std::os::unix::fs::symlink(outside.path(), r.root().join("link")).unwrap();
        std::fs::write(r.root().join("ok.mp4"), b"x").unwrap();
        assert!(matches!(
            r.resolve_existing("link/secret.mp4"),
            Err(PathError::OutsideRoot(_))
        ));
        assert!(r.resolve_existing("ok.mp4").is_ok());
    }
}
