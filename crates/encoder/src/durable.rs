//! Durable file writes that tolerate filesystems without full-sync support (SMB, Issue #262).
//!
//! Rust's `sync_all`/`sync_data` use `fcntl(F_FULLFSYNC)` on Apple targets; smbfs answers with
//! `ENOTSUP`. We fall back to plain `fsync(2)` and, if that is unsupported too, continue
//! without a sync (warning once per process). Integrity is then guaranteed by the read-back
//! hash comparison in `job::stage_file`.

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Process-wide "already warned" flag.
pub(crate) static SYNC_UNSUPPORTED_WARNED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncKind {
    File,
    Dir,
}

impl SyncKind {
    fn as_str(self) -> &'static str {
        match self {
            SyncKind::File => "file",
            SyncKind::Dir => "dir",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncOutcome {
    Synced,
    Skipped,
}

/// Sync operations; faked in tests.
pub(crate) trait SyncOps {
    fn sync_file(&self, f: &File) -> io::Result<()>;
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
}

/// Real implementation: `sync_all`, then `fsync(2)` if the full sync is unsupported.
pub(crate) struct OsSync;

impl OsSync {
    fn sync(f: &File) -> io::Result<()> {
        match f.sync_all() {
            Err(e) if is_sync_unsupported(&e) => fsync_plain(f),
            other => other,
        }
    }
}

#[cfg(unix)]
fn fsync_plain(f: &File) -> io::Result<()> {
    rustix::fs::fsync(f).map_err(io::Error::from)
}

#[cfg(not(unix))]
fn fsync_plain(_f: &File) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

impl SyncOps for OsSync {
    fn sync_file(&self, f: &File) -> io::Result<()> {
        Self::sync(f)
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        Self::sync(&File::open(dir)?)
    }
}

/// True if the error means "this filesystem cannot sync", not "the sync failed".
pub(crate) fn is_sync_unsupported(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = e.raw_os_error() {
        use rustix::io::Errno;
        return [
            Errno::NOTSUP,
            Errno::OPNOTSUPP,
            Errno::NOSYS,
            Errno::INVAL,
            Errno::NOTTY,
        ]
        .iter()
        .any(|c| c.raw_os_error() == code);
    }
    false
}

/// Tolerates "unsupported" errors (warning once per `warned`), passes all others through.
pub(crate) fn sync_tolerant(
    kind: SyncKind,
    path: &Path,
    res: io::Result<()>,
    warned: &AtomicBool,
) -> io::Result<SyncOutcome> {
    match res {
        Ok(()) => Ok(SyncOutcome::Synced),
        Err(e) if is_sync_unsupported(&e) => {
            if !warned.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    path = %path.display(),
                    kind = kind.as_str(),
                    error = %e,
                    "fsync not supported by filesystem; continuing without sync, integrity is checked by read-back"
                );
            }
            Ok(SyncOutcome::Skipped)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::io::Errno as E;

    fn raw(code: i32) -> io::Error {
        io::Error::from_raw_os_error(code)
    }

    #[cfg(unix)]
    #[test]
    fn classifies_errnos() {
        for c in [
            E::NOTSUP.raw_os_error(),
            E::OPNOTSUPP.raw_os_error(),
            E::NOSYS.raw_os_error(),
            E::INVAL.raw_os_error(),
            E::NOTTY.raw_os_error(),
        ] {
            assert!(is_sync_unsupported(&raw(c)), "errno {c}");
        }
        for c in [
            E::IO.raw_os_error(),
            E::NOSPC.raw_os_error(),
            E::DQUOT.raw_os_error(),
            E::BADF.raw_os_error(),
        ] {
            assert!(!is_sync_unsupported(&raw(c)), "errno {c}");
        }
        assert!(is_sync_unsupported(&io::Error::from(
            io::ErrorKind::Unsupported
        )));
        assert!(!is_sync_unsupported(&io::Error::other("x")));
    }

    #[cfg(unix)]
    #[test]
    fn tolerant_warns_once_and_passes_other_errors() {
        let warned = AtomicBool::new(false);
        let p = Path::new("x");
        assert_eq!(
            sync_tolerant(SyncKind::File, p, Ok(()), &warned).unwrap(),
            SyncOutcome::Synced
        );
        assert!(!warned.load(Ordering::Relaxed));
        assert_eq!(
            sync_tolerant(
                SyncKind::File,
                p,
                Err(raw(E::NOTSUP.raw_os_error())),
                &warned
            )
            .unwrap(),
            SyncOutcome::Skipped
        );
        assert!(warned.load(Ordering::Relaxed));
        assert_eq!(
            sync_tolerant(
                SyncKind::Dir,
                p,
                Err(raw(E::NOTSUP.raw_os_error())),
                &warned
            )
            .unwrap(),
            SyncOutcome::Skipped
        );
        let err =
            sync_tolerant(SyncKind::File, p, Err(raw(E::IO.raw_os_error())), &warned).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(E::IO.raw_os_error()));
    }
}
