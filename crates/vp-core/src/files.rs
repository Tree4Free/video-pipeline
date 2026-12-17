//! File operations of the pipeline: hashing, atomic moves that never overwrite, free names.
//!
//! The pipeline never deletes a video file. Files move with `rename` inside the storage root;
//! removing a file means moving it to `trash/`.

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::naming::{MAX_COMPONENT_BYTES, sanitize_component};
use crate::paths::{LogicalPath, PathError, StorageRoot, nfc};

/// Errors of file operations.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error("{op} {path}: {source}")]
    Io {
        op: &'static str,
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("target exists: {0}")]
    TargetExists(String),
    #[error("source is missing: {0}")]
    SourceMissing(String),
}

impl FileError {
    fn io(op: &'static str, path: impl std::fmt::Display, source: std::io::Error) -> Self {
        FileError::Io {
            op,
            path: path.to_string(),
            source,
        }
    }

    /// `EACCES`/`EPERM`: needs a fix of the permissions, not a retry soon.
    pub fn is_permission(&self) -> bool {
        matches!(self, FileError::Io { source, .. }
            if source.kind() == std::io::ErrorKind::PermissionDenied)
    }
}

/// Streaming SHA-256 of a file, lowercase hex.
pub fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn exists(path: &Path) -> Result<bool, FileError> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(FileError::io("stat", path.display(), e)),
    }
}

/// Moves a file inside the storage root with an atomic `rename`. Creates the target folder.
/// Never overwrites: an existing target is an error.
pub fn move_file(
    storage: &StorageRoot,
    from: &LogicalPath,
    to: &LogicalPath,
) -> Result<(), FileError> {
    let src = storage.to_physical(from);
    let dst = storage.to_physical(to);
    move_physical(&src, &dst, from.as_str(), to.as_str())
}

/// Like [`move_file`] for a source given by its path on disk (e.g. an NFD name from macOS).
pub fn move_physical(src: &Path, dst: &Path, from: &str, to: &str) -> Result<(), FileError> {
    if !exists(src)? {
        return Err(FileError::SourceMissing(from.to_owned()));
    }
    if exists(dst)? {
        return Err(FileError::TargetExists(to.to_owned()));
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| FileError::io("create folder", to, e))?;
    }
    std::fs::rename(src, dst).map_err(|e| FileError::io("move", format!("{from} -> {to}"), e))
}

/// `logical` if it is free, otherwise `<stem> (2).<ext>`, `(3)`, ... The suffix counts towards
/// the length limit ([`MAX_COMPONENT_BYTES`]); the stem is shortened before it if needed. A name
/// counts as taken if an entry with the same name after NFC and case folding exists, so the
/// library stays usable on case-insensitive SMB clients.
pub fn free_target(storage: &StorageRoot, logical: &LogicalPath) -> Result<LogicalPath, FileError> {
    let taken = |p: &LogicalPath| -> Result<bool, FileError> {
        let phys = storage.to_physical(p);
        if exists(&phys)? {
            return Ok(true);
        }
        let (Some(dir), Some(name)) = (phys.parent(), phys.file_name()) else {
            return Ok(false);
        };
        let want = nfc(&name.to_string_lossy()).to_lowercase();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(FileError::io("list", dir.display(), e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| FileError::io("list", dir.display(), e))?;
            if nfc(&entry.file_name().to_string_lossy()).to_lowercase() == want {
                return Ok(true);
            }
        }
        Ok(false)
    };
    if !taken(logical)? {
        return Ok(logical.clone());
    }
    let parent = logical.parent();
    let file = logical.file_name();
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (file, None),
    };
    let ext_len = ext.map_or(0, |e| e.len() + 1);
    for n in 2u32.. {
        let suffix = format!(" ({n})");
        let budget = MAX_COMPONENT_BYTES.saturating_sub(ext_len + suffix.len());
        let stem = sanitize_component(stem, budget);
        let name = match ext {
            Some(e) => format!("{stem}{suffix}.{e}"),
            None => format!("{stem}{suffix}"),
        };
        let candidate = match &parent {
            Some(p) => p.join(&name)?,
            None => LogicalPath::new(name)?,
        };
        if !taken(&candidate)? {
            return Ok(candidate);
        }
    }
    unreachable!("u32 range exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_never_overwrites_and_finds_free_names() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        storage.ensure_layout().unwrap();
        let a = LogicalPath::new("work/1/a.mp4").unwrap();
        let b = LogicalPath::new("library/abc/Artist/Title.mp4").unwrap();
        std::fs::create_dir_all(storage.to_physical(&a).parent().unwrap()).unwrap();
        std::fs::write(storage.to_physical(&a), b"one").unwrap();
        assert_eq!(free_target(&storage, &b).unwrap(), b);
        move_file(&storage, &a, &b).unwrap();
        assert!(matches!(
            move_file(&storage, &a, &b),
            Err(FileError::SourceMissing(_))
        ));
        std::fs::write(storage.to_physical(&a), b"two").unwrap();
        assert!(matches!(
            move_file(&storage, &a, &b),
            Err(FileError::TargetExists(_))
        ));
        // Case-insensitive collision.
        let upper = LogicalPath::new("library/abc/Artist/TITLE.mp4").unwrap();
        let free = free_target(&storage, &upper).unwrap();
        assert_eq!(free.as_str(), "library/abc/Artist/TITLE (2).mp4");
        assert_eq!(
            hash_file(&storage.to_physical(&b)).unwrap(),
            "7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed"
        );
    }
}
