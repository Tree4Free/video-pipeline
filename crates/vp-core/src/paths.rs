//! Logical paths relative to the storage root and the fixed folder layout.
//!
//! All files live below one storage root (`/data` in the container). Every path that is
//! stored in the database or sent over the hash worker API is *logical*: relative to that
//! root, `/`-separated, never absolute and Unicode NFC normalized. Moves between the top
//! level folders are atomic `rename`s because they all live on one file system.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Errors while mapping between logical and physical paths.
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

/// Top level folders below the storage root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    /// Manual drop folder, watched recursively.
    Inbox,
    /// Originals taken over from the inbox, until they are stored: `work/<video-id>/`.
    Work,
    /// Remux output before it is moved into the library: `staging/<video-id>/`.
    Staging,
    /// Final folder structure.
    Library,
    /// Detected duplicates waiting for a decision: `duplicates/<video-id>/`.
    Duplicates,
    /// Rejected files: `rejected/<video-id>/`.
    Rejected,
    /// Files removed by the pipeline; only purged on request: `trash/<id>/`.
    Trash,
}

impl Area {
    pub const ALL: [Area; 7] = [
        Area::Inbox,
        Area::Work,
        Area::Staging,
        Area::Library,
        Area::Duplicates,
        Area::Rejected,
        Area::Trash,
    ];

    /// Folder name below the storage root.
    pub fn dir(self) -> &'static str {
        match self {
            Area::Inbox => "inbox",
            Area::Work => "work",
            Area::Staging => "staging",
            Area::Library => "library",
            Area::Duplicates => "duplicates",
            Area::Rejected => "rejected",
            Area::Trash => "trash",
        }
    }
}

/// Is the file name ignored everywhere (never ingested, never imported, never a reject)?
///
/// Hidden files (including AppleDouble `._*` and `.DS_Store`), `Thumbs.db`, `desktop.ini`
/// and incomplete copies (`.part`, `.tmp`).
pub fn is_ignored_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower.ends_with(".part")
        || lower.ends_with(".tmp")
}

/// Normalizes to Unicode NFC.
pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// A validated logical path, e.g. `library/jkl/Lena Muster/Sommerlied.mp4`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LogicalPath(String);

impl LogicalPath {
    /// Validates `s` (see [`validate_logical`]).
    pub fn new(s: impl Into<String>) -> Result<Self, PathError> {
        let s = s.into();
        validate_logical(&s)?;
        Ok(Self(s))
    }

    /// Builds a path from segments; each segment is NFC normalized first.
    pub fn from_segments<I, S>(segments: I) -> Result<Self, PathError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let joined = segments
            .into_iter()
            .map(|s| nfc(s.as_ref()))
            .collect::<Vec<_>>()
            .join("/");
        Self::new(joined)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Appends one segment (NFC normalized).
    pub fn join(&self, segment: &str) -> Result<Self, PathError> {
        Self::new(format!("{}/{}", self.0, nfc(segment)))
    }

    /// Segments of the path.
    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    /// Last segment (the file name).
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Parent path, `None` for a single segment.
    pub fn parent(&self) -> Option<Self> {
        self.0.rsplit_once('/').map(|(p, _)| Self(p.to_owned()))
    }

    /// Top level area, if the first segment is one of the known folders.
    pub fn area(&self) -> Option<Area> {
        let first = self.segments().next()?;
        Area::ALL.into_iter().find(|a| a.dir() == first)
    }
}

impl fmt::Display for LogicalPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for LogicalPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for LogicalPath {
    type Error = PathError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl FromStr for LogicalPath {
    type Err = PathError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl From<LogicalPath> for String {
    fn from(p: LogicalPath) -> Self {
        p.0
    }
}

/// Checks the rules for logical paths: relative, `/` separated, no empty, `.` or `..`
/// segments, no backslash or NUL, every segment in NFC.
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
        if !unicode_normalization::is_nfc(seg) {
            return Err(PathError::NotNfc(seg.to_owned()));
        }
    }
    Ok(())
}

/// The storage root (`/data` in the container, e.g. `/Volumes/videos` on a Mac).
#[derive(Debug, Clone)]
pub struct StorageRoot {
    root: PathBuf,
}

impl StorageRoot {
    /// `root` must be absolute and exist; it is canonicalized.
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

    /// Physical directory of an area.
    pub fn area_dir(&self, area: Area) -> PathBuf {
        self.root.join(area.dir())
    }

    /// Creates all area folders that do not exist yet.
    pub fn ensure_layout(&self) -> std::io::Result<()> {
        for area in Area::ALL {
            std::fs::create_dir_all(self.area_dir(area))?;
        }
        Ok(())
    }

    /// Pure mapping without file system access.
    pub fn to_physical(&self, logical: &LogicalPath) -> PathBuf {
        logical
            .segments()
            .fold(self.root.clone(), |p, seg| p.join(seg))
    }

    /// Physical path → logical path. The path must lie below the root component-wise.
    /// Segments are NFC normalized (macOS may deliver NFD names over SMB).
    pub fn to_logical(&self, physical: &Path) -> Result<LogicalPath, PathError> {
        let rest = physical
            .strip_prefix(&self.root)
            .map_err(|_| PathError::OutsideRoot(physical.to_owned()))?;
        let mut segs = Vec::new();
        for c in rest.components() {
            match c {
                Component::Normal(s) => segs.push(nfc(s.to_str().ok_or_else(|| {
                    PathError::InvalidComponent(s.to_string_lossy().into_owned())
                })?)),
                Component::ParentDir => return Err(PathError::ParentDir),
                _ => return Err(PathError::OutsideRoot(physical.to_owned())),
            }
        }
        LogicalPath::new(segs.join("/"))
    }

    /// Like [`to_physical`](Self::to_physical), but canonicalizes and checks that the
    /// existing target still lies inside the root after resolving symlinks.
    pub fn resolve_existing(&self, logical: &LogicalPath) -> Result<PathBuf, PathError> {
        let canon = self.to_physical(logical).canonicalize()?;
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

    #[test]
    fn validates_logical_paths() {
        assert!(LogicalPath::new("library/abc/Anna/Video.mp4").is_ok());
        assert!(matches!(LogicalPath::new(""), Err(PathError::Empty)));
        assert!(matches!(LogicalPath::new("/abs"), Err(PathError::Absolute)));
        assert!(matches!(LogicalPath::new("C:/x"), Err(PathError::Absolute)));
        assert!(matches!(
            LogicalPath::new("a/../b"),
            Err(PathError::ParentDir)
        ));
        assert!(matches!(
            LogicalPath::new("a//b"),
            Err(PathError::InvalidComponent(_))
        ));
        assert!(matches!(
            LogicalPath::new("a\\b"),
            Err(PathError::InvalidComponent(_))
        ));
        // "Ü" decomposed (NFD).
        assert!(matches!(
            LogicalPath::new("U\u{308}ber"),
            Err(PathError::NotNfc(_))
        ));
    }

    #[test]
    fn segments_are_normalized() {
        let p = LogicalPath::from_segments(["library", "U\u{308}ber"]).unwrap();
        assert_eq!(p.as_str(), "library/\u{dc}ber");
        assert_eq!(p.area(), Some(Area::Library));
        assert_eq!(p.file_name(), "\u{dc}ber");
        assert_eq!(p.parent().unwrap().as_str(), "library");
    }

    #[test]
    fn maps_between_physical_and_logical() {
        let dir = tempfile::tempdir().unwrap();
        let root = StorageRoot::new(dir.path()).unwrap();
        root.ensure_layout().unwrap();
        let logical = LogicalPath::new("inbox/a b/c.mp4").unwrap();
        let physical = root.to_physical(&logical);
        assert_eq!(
            physical,
            root.root().join("inbox").join("a b").join("c.mp4")
        );
        assert_eq!(root.to_logical(&physical).unwrap(), logical);
        assert!(matches!(
            root.to_logical(Path::new("/elsewhere/x")),
            Err(PathError::OutsideRoot(_))
        ));
        for area in Area::ALL {
            assert!(root.area_dir(area).is_dir());
        }
    }

    #[test]
    fn serde_round_trip_validates() {
        let p: LogicalPath = serde_json::from_str("\"work/1/a.mkv\"").unwrap();
        assert_eq!(serde_json::to_string(&p).unwrap(), "\"work/1/a.mkv\"");
        assert!(serde_json::from_str::<LogicalPath>("\"/etc/passwd\"").is_err());
    }

    #[test]
    fn ignores_system_files() {
        for name in [
            "._x.mp4",
            ".DS_Store",
            "Thumbs.db",
            "desktop.ini",
            "a.mp4.part",
            "b.TMP",
        ] {
            assert!(is_ignored_name(name), "{name}");
        }
        assert!(!is_ignored_name("video.mp4"));
    }
}
