//! Marker `staging/<id>/sort.json`: Fortschritt einer Ablage für den Wiederanlauf.
//!
//! Der Marker enthält alles, um die Events mit **festen IDs** (neu) zu bauen. Nach einem
//! Absturz wird mit derselben ID erneut gesendet (JetStream-Dedupe, Catalog dedupliziert
//! über die Event-ID).

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use vp_common::generated::{
    LibraryMovedV1Reason, LibraryReencodedV1Reason, ProbeInfo, SortRequestedV1, SortRule,
    VerifyCompletedV1,
};

use crate::remux::RemuxSpec;

/// Dateiname des Markers im Staging-Ordner.
pub const MARKER_FILE: &str = "sort.json";

/// Fortschritt der Ablage (Reihenfolge = Ablauf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Geplant, noch nichts verschoben.
    Planned,
    /// Remux erledigt (oder nicht nötig): die abzulegende Datei steht fest (ab v0.7).
    Remuxed,
    /// Datei liegt in der Bibliothek.
    Placed,
    /// Original liegt im Papierkorb (oder fehlte schon bei der Planung).
    OriginalTrashed,
    /// Ersetzte Bestandsdatei liegt im Papierkorb (oder es gab keine).
    ReplacedTrashed,
    /// Alle Dateien verschoben und alle Events gesendet.
    Done,
}

/// Stand des Remux nach MP4 (Design-Doc 7.5); `None` im Marker: kein Remux vorgesehen
/// (ältere Marker, `verify.completed`, Sort-Reject).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemuxState {
    /// Schon MP4: Original wird direkt abgelegt.
    NotNeeded,
    /// `remux_to_mp4: false`.
    Disabled,
    /// Remux ist geplant, aber noch nicht abgeschlossen. `fallback_target` ist der Zielpfad
    /// im Originalcontainer für den Fall, dass der Remux scheitert.
    Planned {
        spec: RemuxSpec,
        fallback_target: String,
    },
    /// Originalcontainer behalten, Warnung `REMUX_SKIPPED`.
    Skipped { reason: String },
    /// Remux fertig und geprüft; die Datei liegt als `staging/<id>/remux.mp4.part`
    /// (bzw. schon in der Bibliothek).
    Done {
        sha256: String,
        result: Box<ProbeInfo>,
    },
    /// Remux oder Prüfung gescheitert: Original abgelegt, Warnung `REMUX_FAILED`.
    Failed { detail: String },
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
    /// Kein Künstler erkannt und `unorganized_fallback: false`: Datei nach `rejected/<id>/`,
    /// `vp.video.rejected` mit `SORT_NO_RULE` (#196).
    Rejected {
        detail: String,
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

/// Fortschritt einer manuellen Zuordnung (`vp.sort.assign`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignStage {
    /// Geplant, noch nichts verschoben.
    Planned,
    /// Datei liegt am neuen Ort.
    Moved,
    /// Alle Events gesendet.
    Done,
}

/// Plan einer manuellen Zuordnung aus `_Unsortiert`; hält Zielpfad und Event-IDs fest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignPlan {
    /// Event-ID des auslösenden `vp.sort.assign` (Idempotenzschlüssel).
    pub command_id: String,
    /// Logischer Pfad vor dem Verschieben (in `_Unsortiert`).
    pub from: String,
    /// Logischer Zielpfad (nach dem Verschieben der tatsächliche Pfad).
    pub to: String,
    /// `None`: filed without an artist into `no_artist_dir` (rule `no_artist`).
    pub artist: Option<String>,
    pub title: String,
    /// Künstler ist neu und wird über `vp.artist.added` (`source: manual`) angelegt.
    pub add_artist_match_key: Option<String>,
    pub artist_event_id: String,
    pub sort_event_id: String,
    pub stage: AssignStage,
    /// Anzahl bereits gesendeter Events (Künstler zuerst, dann `sort.completed`).
    #[serde(default)]
    pub emitted: usize,
    /// `strict_name`: der Zielname ist exakt, bei Kollision wird abgelehnt statt ` (2)` zu
    /// vergeben. Fehlt in alten Markern (= `false`).
    #[serde(default)]
    pub strict: bool,
}

/// Fortschritt einer Verschiebung innerhalb der Bibliothek.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveStage {
    /// Geplant, noch nichts verschoben.
    Planned,
    /// Datei liegt am neuen Ort.
    Moved,
    /// Alle Events gesendet.
    Done,
}

/// Plan einer Verschiebung einer Bibliotheksdatei (Umbenennen/Zusammenführen/Zuordnen);
/// hält Zielpfad und Event-IDs fest. Die Pläne bleiben als Historie im Marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovePlan {
    /// Event-ID des auslösenden Events/Commands (Idempotenzschlüssel je Video).
    pub cause_event_id: String,
    pub reason: LibraryMovedV1Reason,
    /// Logischer Pfad vor dem Verschieben.
    pub from: String,
    /// Logischer Zielpfad (nach dem Verschieben der tatsächliche Pfad).
    pub to: String,
    /// `None`: the file has no artist (`no_artist_dir`) and keeps none.
    pub artist: Option<String>,
    pub title: String,
    /// Künstler ist neu und wird über `vp.artist.added` (`source: manual`) angelegt.
    #[serde(default)]
    pub add_artist_match_key: Option<String>,
    pub artist_event_id: String,
    /// ID des `vp.library.moved`.
    pub event_id: String,
    pub stage: MoveStage,
    /// Anzahl bereits gesendeter Events (Künstler zuerst, dann `library.moved`).
    #[serde(default)]
    pub emitted: usize,
    /// Strenger Plan (Umbenennen, `strict_name`): Zielname exakt, nie ein Suffix ` (2)`.
    /// Fehlt in alten Markern (= `false`).
    #[serde(default)]
    pub strict: bool,
}

/// Fortschritt des Einsetzens einer kodierten Fassung (Design-Doc 7.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReencodeStage {
    /// Geplant, noch nichts verschoben.
    Planned,
    /// Apply: bisherige Bibliotheksdatei liegt im Papierkorb. Discard: Ergebnis und
    /// Begleitdateien liegen im Papierkorb.
    OldTrashed,
    /// Apply: kodierte Fassung (und Begleitdateien) liegen in der Bibliothek.
    Placed,
    /// Alle Events gesendet, Marker fortgeschrieben.
    Done,
}

/// Verschiebung einer Begleitdatei (z. B. `out.s2.mks`) neben die eingesetzte Datei.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarMove {
    pub from: String,
    /// Logischer Zielpfad (nach dem Verschieben der tatsächliche Pfad).
    pub to: String,
}

/// Entscheidung über eine kodierte Fassung.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReencodeDecision {
    /// Einsetzen: `to` ist der Zielpfad (nach dem `rename` der tatsächliche).
    Apply {
        to: String,
        size_before: u64,
        sidecars: Vec<SidecarMove>,
    },
    /// Verwerfen; Ergebnis und Begleitdateien kommen als `reject` in den Papierkorb.
    Discard {
        reason: LibraryReencodedV1Reason,
        detail: String,
    },
}

/// Plan, eine kodierte Fassung an Stelle der Bibliotheksdatei einzusetzen oder zu verwerfen
/// (`vp.verify.completed` mit `source_sha256`); hält Zielpfade und Event-IDs fest. Die Pläne
/// bleiben als Historie im Marker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReencodePlan {
    /// Event-ID des `vp.verify.completed` (Idempotenzschlüssel).
    pub verify_event_id: String,
    pub verify: VerifyCompletedV1,
    pub decision: ReencodeDecision,
    /// Bibliotheksdatei vor dem Tausch (`previous_path` des Events).
    pub previous_path: String,
    /// Apply: bisherige Bibliotheksdatei (Art `original`).
    pub old_trash: Option<TrashPlan>,
    /// Discard: Ergebnis und Begleitdateien (Art `reject`).
    #[serde(default)]
    pub result_trash: Vec<TrashPlan>,
    /// Hash und Stat der bisherigen Datei (Historie).
    pub previous_sha256: Option<String>,
    pub previous_placed: Option<PlacedFile>,
    /// Größe und Änderungszeit der eingesetzten Datei nach dem `rename` (Apply).
    pub placed: Option<PlacedFile>,
    /// ID des `vp.library.reencoded`.
    pub event_id: String,
    pub stage: ReencodeStage,
    /// Anzahl bereits gesendeter Events (`trash.added` zuerst, dann `library.reencoded`).
    #[serde(default)]
    pub emitted: usize,
}

/// Größe und Änderungszeit der abgelegten Bibliotheksdatei.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedFile {
    pub size_bytes: u64,
    /// Änderungszeit in Nanosekunden seit der Unix-Epoche (`rename` erhält sie).
    pub mtime_unix_ns: i64,
}

/// Inhalt von `staging/<id>/sort.json`.
///
/// Die Marker sind zugleich der Index der Videos in `_Unsortiert` (siehe
/// [`super::unorganized`]); das Aufräumen von `staging/` darf sie deshalb nicht löschen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SortMarker {
    /// Event-ID des auslösenden `vp.sort.requested` (ab v0.7) bzw. `verify.completed` (bis v0.6,
    /// auch bei einem Retry die Command-ID).
    pub source_event_id: String,
    pub video_id: String,
    pub stage: Stage,
    /// Anzahl bereits gesendeter Events (in der Reihenfolge von `SortMarker::events`).
    pub emitted: usize,
    /// Logischer Pfad der Datei, die abgelegt wird: `work/<id>/…` ab v0.7, `staging/<id>/…`
    /// bis v0.6 (dort hieß das Feld `staging_path`).
    #[serde(alias = "staging_path")]
    pub source_path: String,
    /// Logischer Zielpfad in der Bibliothek.
    pub target: String,
    pub result: SortResult,
    pub artist_event_id: String,
    pub sort_event_id: String,
    pub replaced_video_id: Option<String>,
    pub original: Option<TrashPlan>,
    pub replaced: Option<TrashPlan>,
    /// Originalname aus `verify.completed` (für das Nachsortieren). Ältere Marker: `None`.
    #[serde(default)]
    pub original_name: Option<String>,
    /// Pfad des Originals relativ zur Inbox (für den Elternordner-Hinweis). Ältere Marker: `None`.
    #[serde(default)]
    pub inbox_relpath: Option<String>,
    /// Payload des auslösenden `verify.completed` (inkl. `original_path`); damit lässt sich ein
    /// Sort-Reject ohne erneutes Event wiederholen (#212). Ältere Marker: `None`.
    #[serde(default)]
    pub verify: Option<VerifyCompletedV1>,
    /// Payload des auslösenden `vp.sort.requested` (ab v0.7); damit lässt sich ein Sort-Reject
    /// wiederholen (#212). Bei Markern aus `verify.completed`: `None`.
    #[serde(default)]
    pub request: Option<SortRequestedV1>,
    /// SHA-256 der aktuellen Bibliotheksdatei (ab v0.7; Quelle für `source_sha256` des Re-Encodes, 7.6).
    #[serde(default)]
    pub sha256: Option<String>,
    /// Größe und Änderungszeit der aktuellen Bibliotheksdatei direkt nach dem `rename` (ab v0.7). Damit
    /// prüft das Einsetzen einer kodierten Fassung, ob die Datei unverändert ist (7.6, #329).
    #[serde(default)]
    pub placed: Option<PlacedFile>,
    /// Remux nach MP4 vor der Ablage (7.5, ab v0.7).
    #[serde(default)]
    pub remux: Option<RemuxState>,
    /// Manuelle Zuordnung, falls eine begonnen wurde.
    #[serde(default)]
    pub assign: Option<AssignPlan>,
    /// Verschiebungen innerhalb der Bibliothek, älteste zuerst (`target`/`result` bleiben
    /// unverändert; den aktuellen Stand liefert `relocate::current`).
    #[serde(default)]
    pub moves: Vec<MovePlan>,
    /// Eingesetzte oder verworfene kodierte Fassungen (7.6), älteste zuerst. Nach einem
    /// Einsetzen beschreiben `sha256`, `placed` und der aktuelle Pfad (siehe
    /// `library_index::set_current_path`) die neue Datei; die Historie steht hier.
    #[serde(default)]
    pub reencodes: Vec<ReencodePlan>,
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
            source_path: "staging/x/out.mp4".into(),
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
            original_name: Some("Lena - Lied.mkv".into()),
            inbox_relpath: None,
            verify: None,
            request: None,
            sha256: None,
            placed: None,
            remux: None,
            assign: None,
            moves: Vec::new(),
            reencodes: Vec::new(),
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
    fn old_marker_without_new_fields_loads() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = serde_json::to_value(sample()).unwrap();
        for k in [
            "original_name",
            "inbox_relpath",
            "verify",
            "request",
            "sha256",
            "placed",
            "remux",
            "assign",
            "moves",
            "reencodes",
        ] {
            v.as_object_mut().unwrap().remove(k);
        }
        std::fs::write(dir.path().join(MARKER_FILE), v.to_string()).unwrap();
        let m = SortMarker::load(dir.path()).unwrap().unwrap();
        assert_eq!(
            (m.original_name, m.inbox_relpath, m.assign),
            (None, None, None)
        );
        assert!(m.reencodes.is_empty());
        assert_eq!(m.remux, None);
    }

    #[test]
    fn old_marker_with_staging_path_still_loads() {
        let mut v = serde_json::to_value(sample()).unwrap();
        let o = v.as_object_mut().unwrap();
        let path = o.remove("source_path").unwrap();
        o.insert("staging_path".into(), path);
        let m: SortMarker = serde_json::from_value(v).unwrap();
        assert_eq!(m.source_path, "staging/x/out.mp4");
        assert_eq!((m.request, m.sha256, m.placed), (None, None, None));
    }

    #[test]
    fn rejected_result_roundtrips_and_old_results_stay_readable() {
        let r = SortResult::Rejected {
            detail: "no artist".into(),
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["kind"], "rejected");
        assert_eq!(serde_json::from_value::<SortResult>(v).unwrap(), r);
        let old: SortResult =
            serde_json::from_str(r#"{"kind":"unorganized","title":"x"}"#).unwrap();
        assert_eq!(old, SortResult::Unorganized { title: "x".into() });
    }

    #[test]
    fn remux_state_roundtrips() {
        let spec = RemuxSpec {
            hvc1: true,
            subtitles_to_mov_text: false,
        };
        for state in [
            RemuxState::NotNeeded,
            RemuxState::Disabled,
            RemuxState::Planned {
                spec,
                fallback_target: "library/a/b/c.mkv".into(),
            },
            RemuxState::Skipped {
                reason: "Audio dts".into(),
            },
            RemuxState::Failed {
                detail: "boom".into(),
            },
        ] {
            let v = serde_json::to_value(&state).unwrap();
            assert_eq!(serde_json::from_value::<RemuxState>(v).unwrap(), state);
        }
        let v = serde_json::to_value(RemuxState::Skipped { reason: "x".into() }).unwrap();
        assert_eq!(v["kind"], "skipped");
        let mut m = sample();
        m.remux = Some(RemuxState::Disabled);
        let dir = tempfile::tempdir().unwrap();
        m.save(dir.path()).unwrap();
        assert_eq!(SortMarker::load(dir.path()).unwrap(), Some(m));
    }

    #[test]
    fn corrupt_marker_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MARKER_FILE), b"{").unwrap();
        assert!(SortMarker::load(dir.path()).is_err());
    }

    #[test]
    fn stages_are_ordered() {
        assert!(Stage::Planned < Stage::Remuxed);
        assert!(Stage::Remuxed < Stage::Placed);
        assert!(Stage::ReplacedTrashed < Stage::Done);
    }
}
