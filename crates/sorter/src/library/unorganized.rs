//! Index der Videos in `_Unsortiert`, aufgebaut aus den Markern unter `staging/*/sort.json`.
//!
//! Der Catalog bleibt die maßgebliche Anzeige (`/unsorted`); dieser Index dient dem Sorter für
//! das Nachsortieren. Fehlt ein Marker (z. B. von Hand gelöscht), taucht das Video hier nicht auf.
//! Das Aufräumen von `staging/` darf Marker daher nicht löschen.

use vp_common::paths::StorageRoot;

use super::LibraryError;
use super::marker::{SortMarker, SortResult, Stage};

const MARKER_DIR: &str = "staging";
use crate::naming::LIBRARY_EXTENSION;

/// Ein Video in `_Unsortiert`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnorganizedEntry {
    pub video_id: String,
    /// Aktueller logischer Pfad in `_Unsortiert`.
    pub path: String,
    /// Originalname mit Endung (Marker ohne Namen: abgeleitet aus Titel und Endung).
    pub original_name: String,
    /// Elternordner des Originals in der Inbox, falls vorhanden.
    pub parent_folder: Option<String>,
}

/// Alle fertig abgelegten Videos in `_Unsortiert`, die noch nicht zugeordnet wurden und deren
/// Datei noch existiert. Sortiert nach Video-ID. Unlesbare Marker werden übersprungen.
pub fn unorganized(storage: &StorageRoot) -> Result<Vec<UnorganizedEntry>, LibraryError> {
    let staging = storage.to_physical(MARKER_DIR)?;
    let dirs = match std::fs::read_dir(&staging) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(LibraryError::io(format!("read {MARKER_DIR}"), e)),
    };
    let mut out = Vec::new();
    for dir in dirs.flatten() {
        if !dir.path().is_dir() {
            continue;
        }
        let marker = match SortMarker::load(&dir.path()) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(dir = %dir.path().display(), error = %e, "unreadable sort marker; skipped");
                continue;
            }
        };
        let SortResult::Unorganized { title } = &marker.result else {
            continue;
        };
        if marker.stage != Stage::Done || marker.assign.is_some() {
            continue;
        }
        if !storage.to_physical(&marker.target)?.is_file() {
            continue;
        }
        let original_name = marker.original_name.clone().unwrap_or_else(|| {
            let ext = marker
                .target
                .rsplit('/')
                .next()
                .and_then(|f| f.rsplit_once('.'))
                .map_or(LIBRARY_EXTENSION, |(_, e)| e);
            format!("{title}.{ext}")
        });
        let parent_folder = marker
            .inbox_relpath
            .as_deref()
            .and_then(|p| p.rsplit('/').nth(1))
            .map(str::to_owned);
        out.push(UnorganizedEntry {
            video_id: marker.video_id.clone(),
            path: marker.target.clone(),
            original_name,
            parent_folder,
        });
    }
    out.sort_by(|a, b| a.video_id.cmp(&b.video_id));
    Ok(out)
}
