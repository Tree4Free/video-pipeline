//! Papierkorb (Design-Doc 7.4, 5.8): Verwerfen von Duplikaten, Wiederherstellen und
//! endgültiges Löschen.
//!
//! **Löschstelle:** [`purge`], [`auto_purge`] und [`purge_entry`] sind die **einzigen** Stellen
//! der Pipeline, die Mediendateien löschen (`remove_file`/`remove_dir_all`), und das nur für
//! Pfade unter `trash/`. Alles andere verschiebt per atomarem `rename` innerhalb von `/data`.
//!
//! **Index:** Jeder Eintrag steht in `trash/.index/<trash_id>.json` ([`index`]). Der Index
//! enthält die feste Event-ID der jeweils nächsten Meldung; ein Wiederanlauf sendet sie mit
//! derselben ID erneut (JetStream-Dedupe).
//!
//! **Nebenläufigkeit:** Aufrufe für denselben Speicher müssen nacheinander erfolgen (der
//! Service serialisiert sie mit `verify.completed`/`sort.assign`).

pub mod index;

use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use vp_common::generated::{
    DuplicateResolution, DuplicateResolveV1, RejectTrashV1, TrashAddedV1, TrashKind, TrashPurgeV1,
    TrashPurgedV1, TrashRestoreV1, TrashRestoredV1, Ulid, VideoId,
};
use vp_common::paths::{PathError, StorageRoot};

pub use index::{TrashEntry, TrashIndex, TrashState};

use crate::library::{EmitError, SortEmitter, SortEnvelope, SortEvent, SortMarker, free_target};

/// Fehler der Papierkorb-Operationen.
#[derive(Debug, thiserror::Error)]
pub enum TrashError {
    /// Vorübergehend: erneut zustellen, der Index setzt fort.
    #[error("i/o error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    Emit(#[from] EmitError),
    /// Dauerhaft: erneutes Zustellen hilft nicht (Kollision, unzulässiger Pfad, ungültiger Command).
    #[error("{0}")]
    Permanent(String),
}

impl TrashError {
    fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub fn is_permanent(&self) -> bool {
        matches!(self, Self::Permanent(_) | Self::Path(_))
    }
}

/// Ausgang von [`discard_duplicate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscardOutcome {
    /// Das Duplikat liegt im Papierkorb (auch bei Wiederholung).
    Discarded { trash_id: String },
    /// Die Aktion ist nicht `discard`.
    NotApplicable,
    /// Nichts zu verwerfen (Ordner und Eintrag fehlen).
    Missing,
}

/// Ausgang von [`trash_reject`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectOutcome {
    /// Die Datei liegt im Papierkorb (auch bei Wiederholung).
    Trashed { trash_id: String },
    /// Nichts zu verschieben (Datei und Eintrag fehlen).
    Missing,
}

/// Ausgang von [`restore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored {
        path: String,
    },
    /// Eintrag unbekannt oder nicht (mehr) im Papierkorb.
    Ignored,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn new_ulid() -> String {
    ulid::Ulid::generate().to_string()
}

fn ulid(s: &str) -> Result<Ulid, TrashError> {
    Ulid::try_from(s).map_err(|e| TrashError::Permanent(format!("invalid ulid {s:?}: {e}")))
}

fn logical<T>(s: &str) -> Result<T, TrashError>
where
    T: for<'a> TryFrom<&'a str>,
    for<'a> <T as TryFrom<&'a str>>::Error: std::fmt::Display,
{
    T::try_from(s).map_err(|e| TrashError::Permanent(format!("invalid path {s:?}: {e}")))
}

fn video_id(entry: &TrashEntry) -> Result<VideoId, TrashError> {
    Ok(VideoId(ulid(&entry.video_id)?))
}

fn envelope(
    entry: &TrashEntry,
    id: &str,
    causation: &Ulid,
    event: SortEvent,
) -> Result<SortEnvelope, TrashError> {
    Ok(SortEnvelope {
        id: ulid(id)?,
        causation_id: causation.clone(),
        video_id: Some(video_id(entry)?),
        event,
    })
}

fn added_event(entry: &TrashEntry) -> Result<TrashAddedV1, TrashError> {
    Ok(TrashAddedV1 {
        kind: entry.kind,
        original_path: logical(&entry.original_path)?,
        path: logical(&entry.path)?,
        size_bytes: entry.size_bytes,
        trash_id: ulid(&entry.trash_id)?,
        video_id: Some(video_id(entry)?),
    })
}

fn save(index: &TrashIndex, entry: &TrashEntry) -> Result<(), TrashError> {
    index
        .save(entry)
        .map_err(|e| TrashError::io(format!("write trash index {}", entry.trash_id), e))
}

fn load_all(index: &TrashIndex) -> Result<Vec<TrashEntry>, TrashError> {
    index
        .list()
        .map_err(|e| TrashError::io("read trash index", e))
}

fn exists(path: &Path, what: &str) -> Result<bool, TrashError> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(TrashError::io(format!("stat {what}"), e)),
    }
}

/// Ergebnis von [`rename_if_free`].
enum Moved {
    /// Verschoben oder (Wiederanlauf) schon am Ziel.
    Done,
    SourceMissing,
    TargetTaken,
}

/// `rename` ohne Überschreiben. Quelle fehlt und Ziel existiert → bereits erledigt.
fn rename_if_free(storage: &StorageRoot, from: &str, to: &str) -> Result<Moved, TrashError> {
    let (src, dst) = (storage.to_physical(from)?, storage.to_physical(to)?);
    match (exists(&src, from)?, exists(&dst, to)?) {
        (false, true) => Ok(Moved::Done),
        (false, false) => Ok(Moved::SourceMissing),
        (true, true) => Ok(Moved::TargetTaken),
        (true, false) => {
            if let Some(dir) = dst.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| TrashError::io(format!("create directory for {to}"), e))?;
            }
            // Kein Kopieren bei EXDEV: alles liegt im selben Dateisystem (Design-Doc 3.3).
            std::fs::rename(&src, &dst)
                .map_err(|e| TrashError::io(format!("rename {from} -> {to}"), e))?;
            Ok(Moved::Done)
        }
    }
}

fn parent(logical: &str) -> &str {
    logical.rsplit_once('/').map_or("", |(d, _)| d)
}

/// Erster Ordner, den es nach Restore/Purge wegzuräumen gilt: der Ordner der Datei bzw. (bei
/// ganzen Ordnern) der Ordner darüber, denn `discarded_duplicate/` selbst ist schon weg.
fn cleanup_start(entry: &TrashEntry) -> String {
    let dir = parent(&entry.path);
    if entry.is_dir_entry() {
        parent(dir)
    } else {
        dir
    }
    .to_owned()
}

/// Räumt leere Ordner `trash/<id>/…` bis einschließlich `trash/<id>` weg (nicht rekursiv,
/// Fehler – z. B. nicht leer – werden ignoriert).
fn cleanup_empty_dirs(storage: &StorageRoot, logical_dir: &str) {
    let mut dir = logical_dir;
    loop {
        let segs: Vec<&str> = dir.split('/').collect();
        if segs.len() < 2 || segs[0] != "trash" || segs[1] == ".index" {
            return;
        }
        let Ok(phys) = storage.to_physical(dir) else {
            return;
        };
        if std::fs::remove_dir(phys).is_err() {
            return;
        }
        dir = parent(dir);
    }
}

// ---------------------------------------------------------------------------------------------
// Verwerfen
// ---------------------------------------------------------------------------------------------

/// Die Mediendatei im Duplikat-Ordner (`original.<ext>`); der Ingest-Marker bleibt im Ordner.
fn media_file(dir: &Path) -> Result<Option<String>, TrashError> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(TrashError::io(format!("read {}", dir.display()), e)),
    };
    let mut names = Vec::new();
    for item in rd {
        let item = item.map_err(|e| TrashError::io("read duplicate directory", e))?;
        let name = item.file_name().to_string_lossy().into_owned();
        let is_file = item.file_type().is_ok_and(|t| t.is_file());
        if is_file && name.starts_with("original") && !name.ends_with(".part") {
            names.push(name);
        }
    }
    names.sort();
    Ok(names.into_iter().next())
}

/// `vp.duplicate.resolve` mit `discard`: `duplicates/<id>/` → `trash/<id>/discarded_duplicate/`
/// per **einem** `rename`, dann `vp.trash.added`. Andere Aktionen gehören dem Analyzer.
pub async fn discard_duplicate<E: SortEmitter>(
    cmd_id: &Ulid,
    cmd: &DuplicateResolveV1,
    storage: &StorageRoot,
    emitter: &E,
) -> Result<DiscardOutcome, TrashError> {
    if cmd.action != DuplicateResolution::Discard {
        return Ok(DiscardOutcome::NotApplicable);
    }
    let id = cmd.video_id.0.to_string();
    let index = TrashIndex::new(storage);
    let (cmd_s, kind) = (cmd_id.to_string(), TrashKind::DiscardedDuplicate);
    let existing = load_all(&index)?.into_iter().find(|e| {
        e.video_id == id
            && e.kind == kind
            && (e.command_id.as_deref() == Some(cmd_s.as_str())
                || (!e.added_emitted && e.state == TrashState::InTrash))
    });
    let mut entry = match existing {
        Some(e) => e,
        None => {
            let src_dir = format!("duplicates/{id}");
            let phys = storage.to_physical(&src_dir)?;
            let Some(file) = media_file(&phys)? else {
                tracing::warn!(video_id = %id, "no duplicate to discard; ignored");
                return Ok(DiscardOutcome::Missing);
            };
            let size = std::fs::metadata(phys.join(&file))
                .map_err(|e| TrashError::io(format!("stat {src_dir}/{file}"), e))?
                .len();
            let entry = TrashEntry {
                trash_id: new_ulid(),
                video_id: id.clone(),
                kind,
                path: format!("trash/{id}/discarded_duplicate/{file}"),
                original_path: format!("{src_dir}/{file}"),
                size_bytes: size,
                added_at: now_secs(),
                added_event_id: new_ulid(),
                added_emitted: false,
                command_id: Some(cmd_s),
                state: TrashState::InTrash,
            };
            // Values must fit the generated types before anything moves.
            added_event(&entry)?;
            save(&index, &entry)?;
            entry
        }
    };
    if entry.state == TrashState::InTrash && !entry.added_emitted {
        match rename_if_free(storage, parent(&entry.original_path), parent(&entry.path))? {
            Moved::Done => {}
            Moved::SourceMissing => {
                return Err(TrashError::Permanent(format!(
                    "duplicate {} vanished before it could be discarded",
                    entry.video_id
                )));
            }
            Moved::TargetTaken => {
                return Err(TrashError::Permanent(format!(
                    "trash target {} already exists; duplicate {} not discarded",
                    parent(&entry.path),
                    entry.video_id
                )));
            }
        }
        let ev = envelope(
            &entry,
            &entry.added_event_id,
            cmd_id,
            SortEvent::TrashAdded(added_event(&entry)?),
        )?;
        emitter.emit(&ev).await?;
        entry.added_emitted = true;
        save(&index, &entry)?;
    }
    Ok(DiscardOutcome::Discarded {
        trash_id: entry.trash_id,
    })
}

/// `vp.reject.trash`: `rejected/<id>/<datei>` (bzw. `work/<id>/<datei>` bei Encoder-Rejects)
/// → `trash/<id>/reject/<datei>` per `rename`, dann `vp.trash.added` (Art `reject`). Der
/// Index-Eintrag entsteht vor dem Verschieben; ein Wiederanlauf setzt dort fort. Wiederherstellen
/// geht über [`restore`] zurück an `original_path`.
pub async fn trash_reject<E: SortEmitter>(
    cmd_id: &Ulid,
    cmd: &RejectTrashV1,
    storage: &StorageRoot,
    emitter: &E,
) -> Result<RejectOutcome, TrashError> {
    let id = cmd.video_id.0.to_string();
    let path = cmd.path.as_str().to_owned();
    if !(path.starts_with("rejected/") || path.starts_with("work/")) {
        return Err(TrashError::Permanent(format!(
            "reject path {path:?} is neither under rejected/ nor work/"
        )));
    }
    let outcome = trash_file(cmd_id, &id, &path, TrashKind::Reject, storage, emitter).await?;
    // A sort reject (#212) leaves the original in `work/<id>/`; it travels along as its own
    // entry (kind `original`), so no orphan stays behind and both can be restored separately.
    if matches!(outcome, RejectOutcome::Trashed { .. })
        && let Some(original) = sort_reject_original(&id, &path, storage)?
    {
        match trash_file(
            cmd_id,
            &id,
            &original,
            TrashKind::Original,
            storage,
            emitter,
        )
        .await
        {
            Ok(RejectOutcome::Trashed { .. }) => {}
            Ok(RejectOutcome::Missing) => {
                tracing::warn!(video_id = %id, %original, "original of sort reject is gone; not trashed");
            }
            // The reject itself is already in the trash and stays there.
            Err(TrashError::Permanent(e)) => {
                tracing::warn!(video_id = %id, %original, error = %e, "original of sort reject not trashed");
            }
            Err(e) => return Err(e),
        }
    }
    Ok(outcome)
}

/// Logical path of the original for a reject file that came from a sort reject (marker
/// `staging/<id>/sort.json`, result `rejected`, `target == path`); `None` for all other rejects.
fn sort_reject_original(
    id: &str,
    path: &str,
    storage: &StorageRoot,
) -> Result<Option<String>, TrashError> {
    if !path.starts_with("rejected/") {
        return Ok(None);
    }
    let dir = storage.to_physical(&format!("staging/{id}"))?;
    let marker = SortMarker::load(&dir)
        .map_err(|e| TrashError::io(format!("read sort marker of {id}"), e))?;
    Ok(marker
        .filter(|m| {
            m.target == path && matches!(m.result, crate::library::SortResult::Rejected { .. })
        })
        .and_then(|m| m.verify)
        .map(|v| v.original_path.to_string()))
}

/// Moves one file into `trash/<id>/<kind>/<file>` (index entry first, then `rename`, then
/// `vp.trash.added`); idempotent per (command, path).
async fn trash_file<E: SortEmitter>(
    cmd_id: &Ulid,
    id: &str,
    path: &str,
    kind: TrashKind,
    storage: &StorageRoot,
    emitter: &E,
) -> Result<RejectOutcome, TrashError> {
    let (id, path) = (id.to_owned(), path.to_owned());
    let sub = match kind {
        TrashKind::Original => "original",
        _ => "reject",
    };
    let Some(file) = path.rsplit('/').next().filter(|f| !f.is_empty()) else {
        return Err(TrashError::Permanent(format!(
            "reject path {path:?} has no file name"
        )));
    };
    let index = TrashIndex::new(storage);
    let cmd_s = cmd_id.to_string();
    let existing = load_all(&index)?.into_iter().find(|e| {
        e.video_id == id
            && e.kind == kind
            && e.original_path == path
            && (e.command_id.as_deref() == Some(cmd_s.as_str())
                || (!e.added_emitted && e.state == TrashState::InTrash))
    });
    let mut entry = match existing {
        Some(e) => e,
        None => {
            let phys = storage.to_physical(&path)?;
            let meta = match std::fs::metadata(&phys) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    tracing::warn!(video_id = %id, %path, "no reject file to trash; ignored");
                    return Ok(RejectOutcome::Missing);
                }
                Err(e) => return Err(TrashError::io(format!("stat {path}"), e)),
            };
            let entry = TrashEntry {
                trash_id: new_ulid(),
                video_id: id.clone(),
                kind,
                path: format!("trash/{id}/{sub}/{file}"),
                original_path: path.clone(),
                size_bytes: meta.len(),
                added_at: now_secs(),
                added_event_id: new_ulid(),
                added_emitted: false,
                command_id: Some(cmd_s),
                state: TrashState::InTrash,
            };
            // Values must fit the generated types before anything moves.
            added_event(&entry)?;
            save(&index, &entry)?;
            entry
        }
    };
    if entry.state == TrashState::InTrash && !entry.added_emitted {
        match rename_if_free(storage, &entry.original_path, &entry.path)? {
            Moved::Done => {}
            Moved::SourceMissing => {
                return Err(TrashError::Permanent(format!(
                    "reject file {} vanished before it could be trashed",
                    entry.original_path
                )));
            }
            Moved::TargetTaken => {
                return Err(TrashError::Permanent(format!(
                    "trash target {} already exists; reject {} not trashed",
                    entry.path, entry.original_path
                )));
            }
        }
        let ev = envelope(
            &entry,
            &entry.added_event_id,
            cmd_id,
            SortEvent::TrashAdded(added_event(&entry)?),
        )?;
        emitter.emit(&ev).await?;
        entry.added_emitted = true;
        save(&index, &entry)?;
    }
    Ok(RejectOutcome::Trashed {
        trash_id: entry.trash_id,
    })
}

// ---------------------------------------------------------------------------------------------
// Wiederherstellen
// ---------------------------------------------------------------------------------------------

/// `vp.trash.restore`: zurück an den ursprünglichen Ort (bei Kollision ` (2)` …, nie
/// überschreiben), dann `vp.trash.restored` mit dem tatsächlichen Ziel.
pub async fn restore<E: SortEmitter>(
    cmd_id: &Ulid,
    cmd: &TrashRestoreV1,
    storage: &StorageRoot,
    emitter: &E,
) -> Result<RestoreOutcome, TrashError> {
    let id = cmd.trash_id.to_string();
    let index = TrashIndex::new(storage);
    let Some(mut entry) = index
        .load(&id)
        .map_err(|e| TrashError::io(format!("read trash index {id}"), e))?
    else {
        tracing::warn!(trash_id = %id, "restore of unknown trash entry; ignored");
        return Ok(RestoreOutcome::Ignored);
    };
    let (mut to, event_id) = match &entry.state {
        TrashState::InTrash => {
            let to = if entry.is_dir_entry() {
                // Der Ordner kommt als Ganzes zurück; ein belegter Ordner wird nicht angetastet.
                let dir = parent(&entry.original_path);
                if exists(&storage.to_physical(dir)?, dir)? {
                    return Err(TrashError::Permanent(format!(
                        "cannot restore {id}: {dir} already exists"
                    )));
                }
                entry.original_path.clone()
            } else {
                free_target(storage, &entry.original_path)
                    .map_err(|e| TrashError::Permanent(e.to_string()))?
            };
            (to, new_ulid())
        }
        TrashState::Restoring { to, event_id } => (to.clone(), event_id.clone()),
        TrashState::Restored { to, .. } => {
            return Ok(RestoreOutcome::Restored { path: to.clone() });
        }
        _ => {
            tracing::warn!(trash_id = %id, "restore of purged trash entry; ignored");
            return Ok(RestoreOutcome::Ignored);
        }
    };
    entry.state = TrashState::Restoring {
        to: to.clone(),
        event_id: event_id.clone(),
    };
    save(&index, &entry)?;

    loop {
        let (from_l, to_l) = if entry.is_dir_entry() {
            (parent(&entry.path).to_owned(), parent(&to).to_owned())
        } else {
            (entry.path.clone(), to.clone())
        };
        match rename_if_free(storage, &from_l, &to_l)? {
            Moved::Done => break,
            Moved::SourceMissing => {
                return Err(TrashError::Permanent(format!(
                    "trash file {} of entry {id} is missing",
                    entry.path
                )));
            }
            Moved::TargetTaken if entry.is_dir_entry() => {
                return Err(TrashError::Permanent(format!(
                    "cannot restore {id}: {to_l} already exists"
                )));
            }
            Moved::TargetTaken => {
                // Ziel ist nach der Planung von außen belegt worden: neuer freier Name.
                to = free_target(storage, &entry.original_path)
                    .map_err(|e| TrashError::Permanent(e.to_string()))?;
                entry.state = TrashState::Restoring {
                    to: to.clone(),
                    event_id: event_id.clone(),
                };
                save(&index, &entry)?;
            }
        }
    }
    cleanup_empty_dirs(storage, &cleanup_start(&entry));
    let ev = envelope(
        &entry,
        &event_id,
        cmd_id,
        SortEvent::Restored(TrashRestoredV1 {
            path: logical(&to)?,
            trash_id: ulid(&entry.trash_id)?,
            video_id: Some(video_id(&entry)?),
        }),
    )?;
    emitter.emit(&ev).await?;
    entry.state = TrashState::Restored {
        to: to.clone(),
        event_id,
    };
    save(&index, &entry)?;
    Ok(RestoreOutcome::Restored { path: to })
}

// ---------------------------------------------------------------------------------------------
// Endgültig löschen
// ---------------------------------------------------------------------------------------------

/// Physischer Pfad unter `trash/`; alles andere (auch `trash/.index`, `trash/<x>` selbst) ist
/// ein Fehler. Schutz gegen manipulierte Index-Dateien.
fn trash_physical(storage: &StorageRoot, logical: &str) -> Result<std::path::PathBuf, TrashError> {
    let segs: Vec<&str> = logical.split('/').collect();
    if segs.len() < 3 || segs[0] != "trash" || segs[1] == ".index" {
        return Err(TrashError::Permanent(format!(
            "refusing to delete {logical:?}: not inside trash/"
        )));
    }
    let phys = storage.to_physical(logical)?;
    if !phys.starts_with(storage.root().join("trash")) {
        return Err(TrashError::Permanent(format!(
            "refusing to delete {logical:?}: outside trash/"
        )));
    }
    Ok(phys)
}

/// Why a requested entry was not purged by `vp.trash.purge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeSkip {
    /// No index entry with this ID.
    Unknown,
    /// The entry was (or is being) restored; its file is not in the trash any more.
    Restored,
}

/// Outcome of [`purge_entry`] for one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeEntryOutcome {
    /// File removed, `vp.trash.purged` sent.
    Purged,
    /// Entry was already purged; only `vp.trash.purged` was sent again (same event ID).
    Reemitted,
    Skipped(PurgeSkip),
}

/// Result of a `vp.trash.purge` command, per entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgeReport {
    pub purged: Vec<String>,
    /// Already purged entries for which `vp.trash.purged` was sent again.
    pub reemitted: Vec<String>,
    pub skipped: Vec<(String, PurgeSkip)>,
    /// `all: true` only: already purged entries that were left alone (no event re-sent, the
    /// index keeps them forever).
    pub already_purged: usize,
}

impl PurgeReport {
    /// Number of entries that ended up confirmed with `vp.trash.purged`.
    pub fn confirmed(&self) -> usize {
        self.purged.len() + self.reemitted.len()
    }
}

fn purged_event(
    entry: &TrashEntry,
    event_id: &str,
    causation: &Ulid,
) -> Result<SortEnvelope, TrashError> {
    envelope(
        entry,
        event_id,
        causation,
        SortEvent::Purged(TrashPurgedV1 {
            path: logical(&entry.path)?,
            size_bytes: entry.size_bytes,
            trash_id: ulid(&entry.trash_id)?,
            video_id: Some(video_id(entry)?),
        }),
    )
}

/// Löscht einen Eintrag endgültig und sendet `vp.trash.purged` (idempotent, feste Event-ID).
/// Ein schon gelöschter Eintrag löscht nichts, sendet aber `vp.trash.purged` mit der
/// gespeicherten Event-ID erneut (holt eine verpasste Bestätigung nach). Wiederhergestellte
/// Einträge werden übergangen.
pub async fn purge_entry<E: SortEmitter>(
    entry: &TrashEntry,
    causation: &Ulid,
    storage: &StorageRoot,
    emitter: &E,
) -> Result<PurgeEntryOutcome, TrashError> {
    let index = TrashIndex::new(storage);
    let mut entry = entry.clone();
    let event_id = match &entry.state {
        TrashState::InTrash => new_ulid(),
        TrashState::Purging { event_id } => event_id.clone(),
        TrashState::Purged { event_id } => {
            // No file access: the file is gone, only the confirmation is repeated.
            let ev = purged_event(&entry, event_id, causation)?;
            tracing::warn!(trash_id = %entry.trash_id, "purge of already purged entry; trash.purged re-sent");
            emitter.emit(&ev).await?;
            return Ok(PurgeEntryOutcome::Reemitted);
        }
        TrashState::Restoring { .. } | TrashState::Restored { .. } => {
            tracing::warn!(trash_id = %entry.trash_id, state = ?entry.state, "purge skipped: entry was restored");
            return Ok(PurgeEntryOutcome::Skipped(PurgeSkip::Restored));
        }
    };
    // Pfad prüfen, bevor irgendetwas gespeichert oder gelöscht wird.
    let target = if entry.is_dir_entry() {
        parent(&entry.path).to_owned()
    } else {
        entry.path.clone()
    };
    let phys = trash_physical(storage, &target)?;
    entry.state = TrashState::Purging {
        event_id: event_id.clone(),
    };
    save(&index, &entry)?;

    let removed = if entry.is_dir_entry() {
        std::fs::remove_dir_all(&phys)
    } else {
        std::fs::remove_file(&phys)
    };
    match removed {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            tracing::warn!(trash_id = %entry.trash_id, path = %target, "trash file already gone");
        }
        Err(e) => return Err(TrashError::io(format!("delete {target}"), e)),
    }
    cleanup_empty_dirs(storage, &cleanup_start(&entry));
    let ev = purged_event(&entry, &event_id, causation)?;
    emitter.emit(&ev).await?;
    entry.state = TrashState::Purged { event_id };
    save(&index, &entry)?;
    Ok(PurgeEntryOutcome::Purged)
}

/// `vp.trash.purge`: einzelne Einträge oder alle. Der Report nennt je Eintrag, was geschah;
/// unbekannte und wiederhergestellte Einträge werden mit `warn` übersprungen.
pub async fn purge<E: SortEmitter>(
    cmd_id: &Ulid,
    cmd: &TrashPurgeV1,
    storage: &StorageRoot,
    emitter: &E,
) -> Result<PurgeReport, TrashError> {
    let index = TrashIndex::new(storage);
    let mut report = PurgeReport::default();
    let entries = match (&cmd.trash_ids, &cmd.all) {
        (Some(ids), None) => {
            let mut out = Vec::new();
            for id in ids {
                let loaded = index
                    .load(id)
                    .map_err(|e| TrashError::io(format!("read trash index {}", id.as_str()), e))?;
                match loaded {
                    Some(e) => out.push(e),
                    None => {
                        tracing::warn!(
                            trash_id = %id.as_str(),
                            index_dir = %index.dir().display(),
                            "purge of unknown trash entry; ignored"
                        );
                        report
                            .skipped
                            .push((id.as_str().to_owned(), PurgeSkip::Unknown));
                    }
                }
            }
            out
        }
        (None, Some(_)) => {
            let all = load_all(&index)?;
            if all.is_empty() {
                tracing::warn!(index_dir = %index.dir().display(), "purge all: trash index is empty");
            }
            // Re-sending trash.purged for every historic entry would flood the stream; only an
            // explicit trash_ids request re-confirms an already purged entry.
            let (done, open): (Vec<_>, Vec<_>) = all
                .into_iter()
                .partition(|e| matches!(e.state, TrashState::Purged { .. }));
            report.already_purged = done.len();
            open
        }
        _ => {
            return Err(TrashError::Permanent(
                "trash.purge needs exactly one of trash_ids or all".into(),
            ));
        }
    };
    for entry in &entries {
        let id = entry.trash_id.clone();
        match purge_entry(entry, cmd_id, storage, emitter).await? {
            PurgeEntryOutcome::Purged => report.purged.push(id),
            PurgeEntryOutcome::Reemitted => report.reemitted.push(id),
            PurgeEntryOutcome::Skipped(why) => report.skipped.push((id, why)),
        }
    }
    Ok(report)
}

/// Auto-Leeren: Einträge, die vor mindestens `days` Tagen in den Papierkorb kamen.
pub async fn auto_purge<E: SortEmitter>(
    storage: &StorageRoot,
    emitter: &E,
    days: u64,
    now: u64,
) -> Result<usize, TrashError> {
    let max_age = days.saturating_mul(86_400);
    let mut purged = 0;
    for entry in load_all(&TrashIndex::new(storage))? {
        let due = match entry.state {
            TrashState::InTrash => now.saturating_sub(entry.added_at) >= max_age,
            TrashState::Purging { .. } => true,
            _ => false,
        };
        if due {
            let causation = ulid(&entry.added_event_id)?;
            if purge_entry(&entry, &causation, storage, emitter).await? == PurgeEntryOutcome::Purged
            {
                purged += 1;
            }
        }
    }
    Ok(purged)
}

// ---------------------------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------------------------

/// Einmal-Migration: Einträge aus der Zeit vor dem Index aus den Sort-Markern
/// `staging/*/sort.json` übernehmen (nur Dateien, die tatsächlich im Papierkorb liegen).
pub fn migrate_legacy(storage: &StorageRoot) -> Result<usize, TrashError> {
    let index = TrashIndex::new(storage);
    let staging = storage.root().join("staging");
    let rd = match std::fs::read_dir(&staging) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(TrashError::io("read staging", e)),
    };
    let mut added = 0;
    for dir in rd {
        let dir = dir.map_err(|e| TrashError::io("read staging", e))?.path();
        let marker = match SortMarker::load(&dir) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "unreadable sort marker; skipped");
                continue;
            }
        };
        let mtime = std::fs::metadata(dir.join(crate::library::marker::MARKER_FILE))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or_else(now_secs, |d| d.as_secs());
        for (kind, plan) in [
            (TrashKind::Original, &marker.original),
            (TrashKind::Replaced, &marker.replaced),
        ] {
            let Some(plan) = plan.as_ref().filter(|p| !p.skipped) else {
                continue;
            };
            let known = index
                .load(&plan.trash_id)
                .map_err(|e| TrashError::io("read trash index", e))?
                .is_some();
            if known || !exists(&storage.to_physical(&plan.to)?, &plan.to)? {
                continue;
            }
            save(
                &index,
                &TrashEntry {
                    trash_id: plan.trash_id.clone(),
                    video_id: plan.video_id.clone(),
                    kind,
                    path: plan.to.clone(),
                    original_path: plan.from.clone(),
                    size_bytes: plan.size_bytes,
                    added_at: mtime,
                    added_event_id: plan.event_id.clone(),
                    added_emitted: true,
                    command_id: None,
                    state: TrashState::InTrash,
                },
            )?;
            added += 1;
        }
    }
    Ok(added)
}

#[cfg(test)]
mod tests;
