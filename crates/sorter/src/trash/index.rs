//! Papierkorb-Index: je Eintrag eine Datei `trash/.index/<trash_id>.json`.
//!
//! Der Index hält die `trash_id` stabil (Catalog-Projektion, Design-Doc 7.4), den ursprünglichen
//! Ort und den Fortschritt von Wiederherstellen/Löschen samt fester Event-IDs, damit ein
//! Wiederanlauf dieselben Events erneut sendet.

use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use vp_common::generated::TrashKind;
use vp_common::paths::StorageRoot;

/// Logischer Ordner des Index (liegt im Papierkorb, wird nie als Eintrag behandelt).
pub const INDEX_DIR: &str = "trash/.index";

/// Fortschritt eines Eintrags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TrashState {
    /// Liegt im Papierkorb.
    InTrash,
    /// Wiederherstellen begonnen; `to` steht fest, `event_id` gehört zu `vp.trash.restored`.
    Restoring {
        to: String,
        event_id: String,
    },
    Restored {
        to: String,
        event_id: String,
    },
    /// Löschen begonnen; `event_id` gehört zu `vp.trash.purged`.
    Purging {
        event_id: String,
    },
    Purged {
        event_id: String,
    },
}

/// Ein Papierkorb-Eintrag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashEntry {
    pub trash_id: String,
    pub video_id: String,
    pub kind: TrashKind,
    /// Logischer Pfad der Datei im Papierkorb.
    pub path: String,
    /// Logischer Pfad, an den sie zurückgehört.
    pub original_path: String,
    pub size_bytes: u64,
    /// Unix-Sekunden.
    pub added_at: u64,
    /// ID des `vp.trash.added`-Events.
    pub added_event_id: String,
    /// `trash.added` ist gesendet (oder wird vom Erzeuger selbst gesendet, siehe `library`).
    #[serde(default)]
    pub added_emitted: bool,
    /// Command, der den Eintrag angelegt hat (Idempotenz bei `duplicate.resolve`).
    #[serde(default)]
    pub command_id: Option<String>,
    pub state: TrashState,
}

impl TrashEntry {
    /// Ganze Ordner statt einzelner Dateien (verworfenes Duplikat inkl. Ingest-Marker).
    pub fn is_dir_entry(&self) -> bool {
        self.kind == TrashKind::DiscardedDuplicate
    }
}

/// Zugriff auf den Index eines Speichers.
#[derive(Debug, Clone)]
pub struct TrashIndex {
    dir: PathBuf,
}

impl TrashIndex {
    pub fn new(storage: &StorageRoot) -> Self {
        Self {
            dir: storage.root().join(INDEX_DIR),
        }
    }

    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    fn file(&self, trash_id: &str) -> PathBuf {
        self.dir.join(format!("{trash_id}.json"))
    }

    pub fn load(&self, trash_id: &str) -> io::Result<Option<TrashEntry>> {
        match std::fs::read(self.file(trash_id)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Speichert atomar (`.part` + `fsync` + `rename`).
    pub fn save(&self, entry: &TrashEntry) -> io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!("{}.json.part", entry.trash_id));
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(entry).map_err(io::Error::other)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(tmp, self.file(&entry.trash_id))
    }

    /// Legt den Eintrag an, falls es ihn noch nicht gibt; sonst bleibt der vorhandene unberührt.
    pub fn create_if_absent(&self, entry: &TrashEntry) -> io::Result<()> {
        if self.load(&entry.trash_id)?.is_none() {
            self.save(entry)?;
        }
        Ok(())
    }

    /// Alle Einträge, nach `trash_id` (= Anlagezeit) sortiert. Unlesbare Dateien werden
    /// gemeldet und übersprungen.
    pub fn list(&self) -> io::Result<Vec<TrashEntry>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for item in rd {
            let path = item?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            match std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<TrashEntry>(&b).map_err(|e| e.to_string()))
            {
                Ok(e) => out.push(e),
                Err(e) => {
                    tracing::error!(path = %path.display(), error = %e, "unreadable trash index entry; skipped");
                }
            }
        }
        out.sort_by(|a, b| a.trash_id.cmp(&b.trash_id));
        Ok(out)
    }

    /// Einträge mit Zustand [`TrashState::InTrash`].
    pub fn in_trash(&self) -> io::Result<Vec<TrashEntry>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|e| e.state == TrashState::InTrash)
            .collect())
    }
}
