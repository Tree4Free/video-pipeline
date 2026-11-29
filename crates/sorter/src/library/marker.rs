//! Marker `staging/<id>/sort.json`: Fortschritt einer Ablage für den Wiederanlauf.
//!
//! Der Marker enthält alles, um die Events mit **festen IDs** (neu) zu bauen. Nach einem
//! Absturz wird mit derselben ID erneut gesendet (JetStream-Dedupe, Catalog dedupliziert
//! über die Event-ID).

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use vp_common::generated::SortRule;

/// Dateiname des Markers im Staging-Ordner.
pub const MARKER_FILE: &str = "sort.json";

/// Fortschritt der Ablage (Reihenfolge = Ablauf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Geplant, noch nichts verschoben.
    Planned,
    /// Datei liegt in der Bibliothek.
    Placed,
    /// Original liegt im Papierkorb (oder fehlte schon bei der Planung).
    OriginalTrashed,
    /// Ersetzte Bestandsdatei liegt im Papierkorb (oder es gab keine).
    ReplacedTrashed,
    /// Alle Dateien verschoben und alle Events gesendet.
    Done,
}

/// Ergebnis der Namensanalyse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SortResult {
    Sorted {
        artist: String,
        title: String,
        rule: SortRule,
        /// Künstler wird über `vp.artist.added` aufgenommen (Schlüssel = `match_key`).
        add_artist_match_key: Option<String>,
    },
    Unorganized {
        title: String,
    },
}

/// Eine Papierkorb-Verschiebung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashPlan {
    /// ID des `vp.trash.added`-Events.
    pub event_id: String,
    pub trash_id: String,
    pub video_id: String,
    /// Logischer Pfad vor dem Verschieben.
    pub from: String,
    /// Logischer Pfad im Papierkorb (`trash/<id>/<kind>/<datei>`).
    pub to: String,
    pub size_bytes: u64,
    /// Datei war bei der Verschiebung nicht mehr da; kein Event.
    #[serde(default)]
    pub skipped: bool,
}

/// Inhalt von `staging/<id>/sort.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortMarker {
    /// Event-ID des auslösenden `verify.completed`.
    pub source_event_id: String,
    pub video_id: String,
    pub stage: Stage,
    /// Anzahl bereits gesendeter Events (in der Reihenfolge von `SortMarker::events`).
    pub emitted: usize,
    /// Logischer Pfad der Staging-Datei.
    pub staging_path: String,
    /// Logischer Zielpfad in der Bibliothek.
    pub target: String,
    pub result: SortResult,
    pub artist_event_id: String,
    pub sort_event_id: String,
    pub replaced_video_id: Option<String>,
    pub original: Option<TrashPlan>,
    pub replaced: Option<TrashPlan>,
}

impl SortMarker {
    /// Speichert atomar (`.part` + `fsync` + `rename`).
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let tmp = dir.join(format!("{MARKER_FILE}.part"));
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dir.join(MARKER_FILE))
    }

    /// `Ok(None)`, wenn kein Marker existiert.
    pub fn load(dir: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::read(dir.join(MARKER_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(std::io::Error::other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> SortMarker {
        SortMarker {
            source_event_id: "01JD7W3K5Q8Z9X2M4N6P8R0T1V".into(),
            video_id: "01JD7W3K5Q8Z9X2M4N6P8R0T2W".into(),
            stage: Stage::Placed,
            emitted: 1,
            staging_path: "staging/x/out.mp4".into(),
            target: "library/jkl/Lena/Lied.mp4".into(),
            result: SortResult::Sorted {
                artist: "Lena".into(),
                title: "Lied".into(),
                rule: SortRule::Separator,
                add_artist_match_key: Some("lena".into()),
            },
            artist_event_id: "01JD7W3K5Q8Z9X2M4N6P8R0T3X".into(),
            sort_event_id: "01JD7W3K5Q8Z9X2M4N6P8R0T4Y".into(),
            replaced_video_id: None,
            original: None,
            replaced: None,
        }
    }

    #[test]
    fn roundtrip_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(SortMarker::load(dir.path()).unwrap().is_none());
        let m = sample();
        m.save(dir.path()).unwrap();
        assert_eq!(SortMarker::load(dir.path()).unwrap(), Some(m));
        assert!(!dir.path().join("sort.json.part").exists());
    }

    #[test]
    fn corrupt_marker_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MARKER_FILE), b"{").unwrap();
        assert!(SortMarker::load(dir.path()).is_err());
    }

    #[test]
    fn stages_are_ordered() {
        assert!(Stage::Planned < Stage::Placed);
        assert!(Stage::ReplacedTrashed < Stage::Done);
    }
}
