//! Index der Bibliotheksdateien, aufgebaut aus den Markern unter `staging/*/sort.json`.
//!
//! Der Sorter braucht ihn, um beim Umbenennen/Zusammenführen eines Künstlers alle Dateien
//! unter `<Gruppe>/<Künstler>/` zu finden. Dateien ohne Marker (z. B. Import außerhalb der
//! Pipeline) fehlen hier; das Aufräumen von `staging/` darf Marker deshalb nicht löschen.

use vp_common::paths::StorageRoot;

use super::LibraryError;
use super::marker::{AssignStage, MoveStage, ReencodeStage, SortMarker, SortResult, Stage};

const MARKER_DIR: &str = "staging";

/// Eine einsortierte Datei in der Bibliothek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
    pub video_id: String,
    /// Aktueller logischer Pfad (Stand vor einer noch unfertigen Verschiebung).
    pub path: String,
    /// `None`: filed without an artist (`no_artist_dir`).
    pub artist: Option<String>,
    pub title: String,
}

/// Stand der Datei laut Marker: letzte abgeschlossene Verschiebung, sonst abgeschlossene
/// Zuordnung, sonst die ursprüngliche Ablage. `None`, wenn das Video nicht (fertig)
/// einsortiert ist (z. B. noch in `_Unsortiert`).
pub(super) fn current(marker: &SortMarker) -> Option<LibraryEntry> {
    let entry = |path: &str, artist: Option<&str>, title: &str| LibraryEntry {
        video_id: marker.video_id.clone(),
        path: path.to_owned(),
        artist: artist.map(str::to_owned),
        title: title.to_owned(),
    };
    if let Some(p) = marker.moves.iter().rfind(|p| p.stage == MoveStage::Done) {
        return Some(entry(&p.to, p.artist.as_deref(), &p.title));
    }
    if let Some(a) = marker
        .assign
        .as_ref()
        .filter(|a| a.stage == AssignStage::Done)
    {
        return Some(entry(&a.to, a.artist.as_deref(), &a.title));
    }
    match &marker.result {
        SortResult::Sorted { artist, title, .. } if marker.stage == Stage::Done => {
            Some(entry(&marker.target, Some(artist), title))
        }
        _ => None,
    }
}

/// Aktueller logischer Pfad der Bibliotheksdatei, auch in `_Unsortiert`. `None`, wenn die
/// Ablage nicht abgeschlossen ist oder das Video abgelehnt wurde.
///
/// Die Pfadfelder (`target`, `assign.to`, `moves[..].to`) beschreiben den aktuellen Ort; ein
/// Einsetzen einer kodierten Fassung schreibt sie über [`set_current_path`] fort, die Historie
/// steht in `marker.reencodes`.
pub(super) fn current_path(marker: &SortMarker) -> Option<String> {
    if let Some(p) = marker.moves.iter().rfind(|p| p.stage == MoveStage::Done) {
        return Some(p.to.clone());
    }
    if let Some(a) = marker
        .assign
        .as_ref()
        .filter(|a| a.stage == AssignStage::Done)
    {
        return Some(a.to.clone());
    }
    match &marker.result {
        SortResult::Sorted { .. } | SortResult::Unorganized { .. }
            if marker.stage == Stage::Done =>
        {
            Some(marker.target.clone())
        }
        _ => None,
    }
}

/// Schreibt das Feld fort, aus dem [`current_path`] und [`current`] lesen.
pub(super) fn set_current_path(marker: &mut SortMarker, path: String) {
    if let Some(p) = marker
        .moves
        .iter_mut()
        .rfind(|p| p.stage == MoveStage::Done)
    {
        p.to = path;
    } else if let Some(a) = marker
        .assign
        .as_mut()
        .filter(|a| a.stage == AssignStage::Done)
    {
        a.to = path;
    } else {
        marker.target = path;
    }
}

/// Hat das Video eine begonnene, noch nicht abgeschlossene Fassung (7.6)?
pub(super) fn pending_reencode(marker: &SortMarker) -> bool {
    marker
        .reencodes
        .last()
        .is_some_and(|p| p.stage != ReencodeStage::Done)
}

/// Hat das Video eine begonnene, noch nicht abgeschlossene Verschiebung?
pub(super) fn pending_move(marker: &SortMarker) -> bool {
    marker
        .moves
        .last()
        .is_some_and(|p| p.stage != MoveStage::Done)
}

fn markers(storage: &StorageRoot) -> Result<Vec<SortMarker>, LibraryError> {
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
        match SortMarker::load(&dir.path()) {
            Ok(Some(m)) => out.push(m),
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(dir = %dir.path().display(), error = %e, "unreadable sort marker; skipped");
            }
        }
    }
    out.sort_by(|a, b| a.video_id.cmp(&b.video_id));
    Ok(out)
}

fn listed(storage: &StorageRoot, m: &SortMarker) -> Result<Option<LibraryEntry>, LibraryError> {
    let Some(e) = current(m) else { return Ok(None) };
    // Eine unfertige Verschiebung muss fortgesetzt werden können, auch wenn die Datei
    // schon am Ziel liegt.
    if pending_move(m) || storage.to_physical(&e.path)?.is_file() {
        Ok(Some(e))
    } else {
        Ok(None)
    }
}

/// Alle einsortierten Dateien des Künstlers (exakter Name), sortiert nach Video-ID.
pub fn by_artist(storage: &StorageRoot, artist: &str) -> Result<Vec<LibraryEntry>, LibraryError> {
    let mut out = Vec::new();
    for m in markers(storage)? {
        if let Some(e) = listed(storage, &m)?
            && e.artist.as_deref() == Some(artist)
        {
            out.push(e);
        }
    }
    Ok(out)
}

/// Die einsortierte Datei eines Videos, falls vorhanden.
pub fn entry(storage: &StorageRoot, video_id: &str) -> Result<Option<LibraryEntry>, LibraryError> {
    let dir = storage.to_physical(&format!("{MARKER_DIR}/{video_id}"))?;
    match SortMarker::load(&dir) {
        Ok(Some(m)) => listed(storage, &m),
        Ok(None) => Ok(None),
        Err(e) => Err(LibraryError::Marker(e.to_string())),
    }
}
