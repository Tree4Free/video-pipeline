//! Namenskollisionen (Design-Doc 7.2 Schritt 6): Suffix ` (2)`, ` (3)` …, nie überschreiben.

use vp_common::paths::StorageRoot;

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
