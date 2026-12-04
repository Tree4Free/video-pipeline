//! Namenskollisionen (Design-Doc 7.2 Schritt 6): Suffix ` (2)`, ` (3)` …, nie überschreiben.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use vp_common::paths::{StorageRoot, nfc};

use super::LibraryError;
use crate::naming::{MAX_COMPONENT_BYTES, sanitize_component};

/// Liefert `logical`, falls frei, sonst `<stem> (2).<ext>`, `(3)` … bis ein freier Name
/// gefunden ist. Der Suffix zählt zur Längengrenze ([`MAX_COMPONENT_BYTES`]); der Stamm wird
/// bei Bedarf davor gekürzt.
pub fn free_target(storage: &StorageRoot, logical: &str) -> Result<String, LibraryError> {
    let taken = |p: &str| -> Result<bool, LibraryError> {
        let phys = storage.to_physical(p)?;
        match phys.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(LibraryError::io(format!("stat {p}"), e)),
        }
    };
    if !taken(logical)? {
        return Ok(logical.to_owned());
    }
    let (dir, file) = logical
        .rsplit_once('/')
        .map_or(("", logical), |(d, f)| (d, f));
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
        let candidate = if dir.is_empty() {
            name
        } else {
            format!("{dir}/{name}")
        };
        if !taken(&candidate)? {
            return Ok(candidate);
        }
    }
    unreachable!("u32 range exhausted")
}

/// Tatsächlicher Plattenpfad zum logischen Pfad. Logische Pfade sind NFC, die Platte kann
/// (z. B. nach einem Import von macOS) NFD tragen: dann wird im Elternordner ein Eintrag mit
/// gleichem NFC-Namen gesucht. `None`, wenn nichts existiert.
pub(super) fn resolve_on_disk(
    storage: &StorageRoot,
    logical: &str,
) -> Result<Option<PathBuf>, LibraryError> {
    let phys = storage.to_physical(logical)?;
    match phys.symlink_metadata() {
        Ok(_) => return Ok(Some(phys)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(LibraryError::io(format!("stat {logical}"), e)),
    }
    let (Some(dir), Some(name)) = (phys.parent(), phys.file_name()) else {
        return Ok(None);
    };
    let want = nfc(&name.to_string_lossy());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(LibraryError::io(format!("list folder of {logical}"), e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| LibraryError::io(format!("list folder of {logical}"), e))?;
        if nfc(&entry.file_name().to_string_lossy()) == want {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

/// Strenge Kollisionsprüfung: liefert den logischen Pfad der Datei, die den Zielnamen `to`
/// belegt, oder `None`, wenn er frei ist. Eine Kollision ist jeder Eintrag im Zielordner, der
/// nicht dieselbe Datei wie `from` ist (Vergleich `(dev, ino)`) und dessen Name nach NFC und
/// ohne Groß-/Kleinschreibung dem Zielnamen entspricht (exakt, NFD- und Schreibweisen-Variante).
/// Dieselbe Datei (reine Groß-/Kleinschreibungs-Änderung) ist keine Kollision; ein fehlender
/// Zielordner bedeutet frei.
pub(super) fn strict_conflict(
    storage: &StorageRoot,
    from: &str,
    to: &str,
) -> Result<Option<String>, LibraryError> {
    let dst = storage.to_physical(to)?;
    let (Some(dir), Some(name)) = (dst.parent(), dst.file_name()) else {
        return Ok(None);
    };
    let want = nfc(&name.to_string_lossy()).to_lowercase();
    let same = match resolve_on_disk(storage, from)? {
        Some(p) => p
            .symlink_metadata()
            .map(|m| (m.dev(), m.ino()))
            .map_err(|e| LibraryError::io(format!("stat {from}"), e))
            .map(Some)?,
        None => None,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(LibraryError::io(format!("list folder of {to}"), e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| LibraryError::io(format!("list folder of {to}"), e))?;
        let entry_name = nfc(&entry.file_name().to_string_lossy());
        if entry_name.to_lowercase() != want {
            continue;
        }
        let id = entry
            .path()
            .symlink_metadata()
            .map(|m| (m.dev(), m.ino()))
            .map_err(|e| LibraryError::io(format!("stat {to}"), e))?;
        if Some(id) == same {
            continue;
        }
        let logical = to
            .rsplit_once('/')
            .map_or(entry_name.clone(), |(d, _)| format!("{d}/{entry_name}"));
        return Ok(Some(logical));
    }
    Ok(None)
}
