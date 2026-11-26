//! Ablage-Marker `work/<id>/ingest.json`: Fortschritt eines Ingests für den Wiederanlauf.
//!
//! Regel: Umschlag des nächsten Events zuerst im Marker speichern (`pending`), dann senden,
//! dann die Stufe weiterschalten. Nach einem Absturz wird `pending` mit **derselben Event-ID**
//! erneut gesendet (JetStream-Dedupe, Catalog dedupliziert über die Event-ID).

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use vp_common::generated::{Envelope, Origin, RejectReason};

/// Dateiname des Markers im Arbeitsordner.
pub const MARKER_FILE: &str = "ingest.json";

/// Fortschritt eines Ingests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Marker angelegt, Datei noch nicht verschoben.
    Created,
    /// Datei liegt unter `work/<id>/`.
    Moved,
    /// `video.ingested` gesendet.
    Ingested,
    /// `video.probed` gesendet.
    Probed,
    /// `hash.requested` gesendet; Ingest abgeschlossen.
    Done,
    /// Abweisung beschlossen, Datei noch nicht (vollständig) nach `rejected/` verschoben
    /// bzw. Event noch nicht gesendet.
    Rejecting,
    /// `video.rejected` gesendet; Ingest abgeschlossen.
    Rejected,
}

impl Stage {
    /// Ingest abgeschlossen (kein Wiederanlauf nötig).
    pub fn is_final(self) -> bool {
        matches!(self, Stage::Done | Stage::Rejected)
    }
}

/// Welches Event im Umschlag steckt (bestimmt Subject und Payload-Typ beim erneuten Senden).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Ingested,
    Probed,
    HashRequested,
    Rejected,
}

/// Fertig gebauter, noch nicht (bestätigt) gesendeter Umschlag.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    pub kind: EventKind,
    pub envelope: Envelope,
    /// Stufe nach erfolgreichem Senden.
    pub next_stage: Stage,
}

/// Beschlossene Abweisung.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RejectInfo {
    pub reason: RejectReason,
    pub detail: String,
}

/// Inhalt von `work/<id>/ingest.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestMarker {
    pub video_id: String,
    pub original_name: String,
    /// Endung in Kleinbuchstaben, ohne Punkt (leer = keine).
    pub original_ext: String,
    pub inbox_relpath: Option<String>,
    pub origin: Origin,
    pub origin_ref: Option<String>,
    /// Event-ID des auslösenden `file.available` (nur Download).
    pub source_event_id: Option<String>,
    /// Logischer Pfad der Quelldatei (vor dem Verschieben).
    pub source_path: String,
    pub stage: Stage,
    pub pending: Option<Pending>,
    pub reject: Option<RejectInfo>,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub duration_s: Option<f64>,
    /// ID des zuletzt gebauten Events (Verursacher des nächsten).
    pub last_event_id: Option<String>,
}

impl IngestMarker {
    /// Speichert atomar (`.part` + `fsync` + `rename`).
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let tmp = dir.join(format!("{MARKER_FILE}.part"));
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dir.join(MARKER_FILE))
    }

    pub fn load(dir: &Path) -> std::io::Result<Self> {
        let bytes = std::fs::read(dir.join(MARKER_FILE))?;
        serde_json::from_slice(&bytes).map_err(std::io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> IngestMarker {
        IngestMarker {
            video_id: "01JD7W3K5Q8Z9X2M4N6P8R0T1V".into(),
            original_name: "a.mkv".into(),
            original_ext: "mkv".into(),
            inbox_relpath: Some("a.mkv".into()),
            origin: Origin::Manual,
            origin_ref: None,
            source_event_id: None,
            source_path: "inbox/a.mkv".into(),
            stage: Stage::Created,
            pending: None,
            reject: None,
            sha256: None,
            size_bytes: None,
            duration_s: None,
            last_event_id: None,
        }
    }

    #[test]
    fn marker_roundtrip_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = sample();
        m.save(dir.path()).unwrap();
        m.stage = Stage::Moved;
        m.sha256 = Some("ab".repeat(32));
        m.save(dir.path()).unwrap();
        let back = IngestMarker::load(dir.path()).unwrap();
        assert_eq!(back.stage, Stage::Moved);
        assert_eq!(back.sha256, m.sha256);
        assert!(!dir.path().join("ingest.json.part").exists());
    }

    #[test]
    fn stage_progression() {
        assert!(Stage::Created < Stage::Moved && Stage::Moved < Stage::Ingested);
        assert!(Stage::Ingested < Stage::Probed && Stage::Probed < Stage::Done);
        assert!(Stage::Done.is_final() && Stage::Rejected.is_final());
        assert!(!Stage::Rejecting.is_final() && !Stage::Created.is_final());
    }
}
