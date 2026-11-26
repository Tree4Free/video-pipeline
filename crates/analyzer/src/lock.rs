//! Genau eine Analyzer-Instanz: exklusive `flock`-Sperre auf `work/.analyzer.lock`.
//!
//! Der Analyzer läuft nur auf dem NAS (lokales Dateisystem); `flock` auf SMB/NFS ist nicht
//! zuverlässig und nicht vorgesehen (Design-Doc 5.1).

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use fs4::FileExt;

/// Name der Sperrdatei in `work/`.
pub const LOCK_FILE: &str = ".analyzer.lock";

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("Sperrdatei {path} nicht nutzbar: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Sperre {path} ist belegt: läuft bereits eine andere Analyzer-Instanz?")]
    Held { path: PathBuf },
}

/// Gehaltene Sperre; wird beim Drop (bzw. Prozessende) freigegeben.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Legt `work_dir` bei Bedarf an und sperrt `work_dir/.analyzer.lock` ohne zu warten.
    pub fn acquire(work_dir: &Path) -> Result<Self, LockError> {
        let path = work_dir.join(LOCK_FILE);
        let io = |source| LockError::Io {
            path: path.clone(),
            source,
        };
        std::fs::create_dir_all(work_dir).map_err(io)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(io)?;
        match FileExt::try_lock(&file) {
            Ok(()) => Ok(Self { _file: file }),
            Err(fs4::TryLockError::WouldBlock) => Err(LockError::Held { path }),
            Err(fs4::TryLockError::Error(e)) => Err(io(e)),
        }
    }
}
