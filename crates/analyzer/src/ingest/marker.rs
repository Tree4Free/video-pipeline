//! Ablage-Marker `work/<id>/ingest.json`: Fortschritt eines Ingests für den Wiederanlauf.
//!
//! Regel: Umschlag des nächsten Events zuerst im Marker speichern (`pending`), dann senden,
//! dann die Stufe weiterschalten. Nach einem Absturz wird `pending` mit **derselben Event-ID**
//! erneut gesendet (JetStream-Dedupe, Catalog dedupliziert über die Event-ID).

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use vp_common::generated::{Envelope, Origin, RejectReason};
use vp_common::probe::ProbeInfo;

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
    /// Duplikat-Entscheidung getroffen und samt Umschlägen in `decision` gespeichert
    /// (noch nichts verschoben/gesendet).
    Deciding,
    /// Bis v0.6: `video.unique` und `encode.requested.<profil>` gesendet; Datei bleibt in `work/`.
    /// Nur noch zum Lesen alter Marker.
    EncodeRequested,
    /// Ab v0.7: `video.unique` und `sort.requested` gesendet; Datei bleibt in `work/` bis zur
    /// Ablage durch den Sorter.
    SortRequested,
    /// Duplikat: Ordner wird von `work/<id>/` nach `duplicates/<id>/` verschoben.
    DuplicateMoving,
    /// `video.duplicate_detected` gesendet; Datei liegt unter `duplicates/<id>/`.
    DuplicateDetected,
    /// `duplicate.resolve` (replace/not_duplicate) angenommen; `sort.requested` (bis v0.6:
    /// `encode.requested`) samt Umschlag in `resolution` gespeichert, Ordner wird nach
    /// `work/<id>/` zurückverschoben.
    Resolving,
    /// `sort.requested` (bis v0.6: `encode.requested.<profil>`) nach der Auflösung gesendet;
    /// Datei liegt unter `work/<id>/`.
    Resolved,
    /// Retry of a probe or hash reject (`vp.job.retry`, #427): the file moves back from
    /// `rejected/<id>/` to `work/<id>/`, then the ingest continues at
    /// [`IngestMarker::restore_to`].
    Restoring,
}

impl Stage {
    /// Ingest abgeschlossen (kein Wiederanlauf des Ingests nötig). Die Stufen ab `Deciding`
    /// gehören der Duplikat-Entscheidung (`decide`).
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Stage::Done
                | Stage::Rejected
                | Stage::Deciding
                | Stage::EncodeRequested
                | Stage::SortRequested
                | Stage::DuplicateMoving
                | Stage::DuplicateDetected
                | Stage::Resolving
                | Stage::Resolved
        )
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

/// Gespeicherte Duplikat-Entscheidung samt fertig gebauten Umschlägen (Event-IDs bleiben bei
/// jeder Wiederholung gleich).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Decision {
    /// Bis v0.6, kein Treffer: `video.unique` + `encode.requested.<profile>`. Nur noch zum Lesen
    /// alter Marker (ein Wiederanlauf sendet wie bisher).
    Unique {
        profile: String,
        unique: Box<Envelope>,
        encode: Box<Envelope>,
    },
    /// Ab v0.7, kein Treffer: `video.unique` + `sort.requested`.
    UniqueSort {
        unique: Box<Envelope>,
        sort: Box<Envelope>,
    },
    /// Treffer: `video.duplicate_detected`.
    Duplicate { detected: Box<Envelope> },
}

/// Aufgelöstes Duplikat (`vp.duplicate.resolve` mit `replace`/`not_duplicate`): Command und der
/// fertig gebaute `sort.requested`-Umschlag (Event-ID bleibt bei Wiederholungen gleich). Alte
/// Marker (bis v0.6) haben stattdessen `profile` und `encode`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolutionInfo {
    /// Event-ID des Commands, der das Duplikat aufgelöst hat.
    pub command_id: String,
    /// `replace` oder `not_duplicate`.
    pub action: String,
    pub existing_video_id: String,
    /// Bis v0.6: gewähltes Encode-Profil.
    #[serde(default)]
    pub profile: Option<String>,
    /// Bis v0.6: fertiger `encode.requested`-Umschlag.
    #[serde(default)]
    pub encode: Option<Box<Envelope>>,
    /// Ab v0.7: fertiger `sort.requested`-Umschlag.
    #[serde(default)]
    pub sort: Option<Box<Envelope>>,
}

/// Encode decision after the sort (`sort.completed`/`sort.unorganized`), made once per video
/// (design doc 6.8). Stored in the marker before anything is sent; a redelivery of the same
/// event re-sends the stored envelopes (same event IDs), any later sort event changes nothing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncodeDecision {
    /// Event ID of the `sort.completed`/`sort.unorganized` that triggered the decision.
    pub cause_event_id: String,
    pub verdict: EncodeVerdict,
}

/// Result of the [`EncodeDecision`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EncodeVerdict {
    /// Rules met: `encode.scheduled` + `encode.requested.<profile>`.
    Scheduled {
        profile: String,
        scheduled: Box<Envelope>,
        request: Box<Envelope>,
    },
    /// Rules not met; nothing was sent.
    NotScheduled { reason: String },
}

/// Wiederholung eines Encodes (`vp.job.retry`, `stage: encode`, #127, #338): Command und fertig
/// gebaute Umschläge (Event-IDs bleiben bei Wiederholungen gleich).
///
/// Bibliotheksvideo: `profile` gesetzt, `request` = `encode.requested`, `scheduled` =
/// `encode.scheduled` (`reason: retry`). Altfall (abgewiesen, Original in `work/`): `profile`
/// leer, `request` = `sort.requested`. Marker bis v0.7 haben `profile` als String und
/// `encode` statt `request`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryPlan {
    /// Event-ID des Commands.
    pub command_id: String,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(alias = "encode")]
    pub request: Box<Envelope>,
    #[serde(default)]
    pub scheduled: Option<Box<Envelope>>,
    /// Sent by the catalog watchdog for an orphaned encode (counts against
    /// `max_auto_retries`); old markers without the field count as manual.
    #[serde(default)]
    pub automatic: bool,
}

/// What a `vp.encode.select` command led to (stored before anything is sent).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SelectionOutcome {
    /// `encode.scheduled` + `encode.requested.<profile>`.
    Scheduled {
        profile: String,
        scheduled: Box<Envelope>,
        request: Box<Envelope>,
    },
    /// `vp.job.cancel` (`stage: encode`).
    Cancel { cancel: Box<Envelope> },
    /// `vp.encode.failed` (`will_retry: false`).
    Failed { failed: Box<Envelope> },
    /// Nothing sent.
    Recorded { note: String },
}

/// A handled `vp.encode.select` command (one per command ID; a redelivery re-sends the stored
/// envelopes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectionRecord {
    pub command_id: String,
    /// `queue`, `exclude` or `include`.
    pub action: String,
    pub outcome: SelectionOutcome,
}

/// Permanently rejected `vp.job.retry` (#248): command and the finished `video.rejected` (old
/// videos) or `encode.failed` (library videos, #338) envelope (the event ID stays the same on
/// redelivery).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryRejection {
    /// Event ID of the command.
    pub command_id: String,
    pub rejected: Box<Envelope>,
}

/// Permanently rejected `vp.duplicate.resolve` (`replace`/`not_duplicate`, #248).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveRejection {
    /// Event ID of the command.
    pub command_id: String,
    pub rejected: Box<Envelope>,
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
    /// Logischer Pfad der Quelldatei (vor dem Verschieben), NFC-normalisiert.
    pub source_path: String,
    /// Quellpfad relativ zu `storage_root` in der Schreibweise auf der Platte (ggf. NFD, z. B.
    /// von macOS über SMB). Dient nur dem `rename`; alte Marker ohne das Feld nutzen `source_path`.
    #[serde(default)]
    pub source_fs_relpath: Option<String>,
    pub stage: Stage,
    pub pending: Option<Pending>,
    pub reject: Option<RejectInfo>,
    pub sha256: Option<String>,
    /// Probe-Ergebnis (gesetzt, sobald `video.probed` gebaut wurde; alte Marker haben keins).
    #[serde(default)]
    pub probe: Option<ProbeInfo>,
    /// Duplikat-Entscheidung (ab Stufe `Deciding`).
    #[serde(default)]
    pub decision: Option<Decision>,
    /// Auflösung eines Duplikats (ab Stufe `Resolving`).
    #[serde(default)]
    pub resolution: Option<ResolutionInfo>,
    /// Encode decision after the sort (v0.7); set once.
    #[serde(default)]
    pub encode_decision: Option<EncodeDecision>,
    /// Wiederholungen von Encodes, je Command höchstens eine.
    #[serde(default)]
    pub retries: Vec<RetryPlan>,
    /// Command ID of the `vp.encode.select` `exclude` in effect (`None` = not excluded, #338).
    #[serde(default)]
    pub encode_excluded: Option<String>,
    /// ID of the `encode.scheduled` built last (rule, manual, retry); tells whether the catalog
    /// has projected it yet.
    #[serde(default)]
    pub last_scheduled_event_id: Option<String>,
    /// Handled `vp.encode.select` commands, one per command.
    #[serde(default)]
    pub selections: Vec<SelectionRecord>,
    /// Permanently rejected retries (`video.rejected` envelopes), one per command.
    #[serde(default)]
    pub retry_rejections: Vec<RetryRejection>,
    /// Permanently rejected duplicate resolution (`video.rejected` envelope).
    #[serde(default)]
    pub resolve_rejection: Option<ResolveRejection>,
    /// Stage to continue at once [`Stage::Restoring`] has moved the file back to `work/`.
    #[serde(default)]
    pub restore_to: Option<Stage>,
    /// IDs of handled `vp.job.retry` commands (stage `probe`/`hash`) and hash-worker
    /// `vp.video.rejected` events (#427, #428); a redelivery changes nothing.
    #[serde(default)]
    pub handled: Vec<String>,
    pub size_bytes: Option<u64>,
    pub duration_s: Option<f64>,
    /// ID des zuletzt gebauten Events (Verursacher des nächsten).
    pub last_event_id: Option<String>,
}

impl IngestMarker {
    /// Dateiname der Arbeitskopie: `original.<ext>` bzw. `original`.
    pub fn file_name(&self) -> String {
        if self.original_ext.is_empty() {
            "original".to_owned()
        } else {
            format!("original.{}", self.original_ext)
        }
    }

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
            source_fs_relpath: None,
            stage: Stage::Created,
            pending: None,
            reject: None,
            sha256: None,
            probe: None,
            decision: None,
            resolution: None,
            encode_decision: None,
            retries: Vec::new(),
            encode_excluded: None,
            last_scheduled_event_id: None,
            selections: Vec::new(),
            retry_rejections: Vec::new(),
            resolve_rejection: None,
            restore_to: None,
            handled: Vec::new(),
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
    fn old_marker_without_probe_and_decision_loads() {
        let dir = tempfile::tempdir().unwrap();
        let mut v = serde_json::to_value(sample()).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("probe");
        obj.remove("decision");
        obj.remove("resolution");
        obj.remove("encode_decision");
        obj.remove("retries");
        obj.remove("retry_rejections");
        obj.remove("resolve_rejection");
        obj.remove("encode_excluded");
        obj.remove("last_scheduled_event_id");
        obj.remove("selections");
        obj.remove("restore_to");
        obj.remove("handled");
        std::fs::write(
            dir.path().join(MARKER_FILE),
            serde_json::to_vec(&v).unwrap(),
        )
        .unwrap();
        let m = IngestMarker::load(dir.path()).unwrap();
        assert!(
            m.probe.is_none()
                && m.decision.is_none()
                && m.resolution.is_none()
                && m.encode_decision.is_none()
                && m.retries.is_empty()
                && m.retry_rejections.is_empty()
                && m.resolve_rejection.is_none()
                && m.encode_excluded.is_none()
                && m.last_scheduled_event_id.is_none()
                && m.selections.is_empty()
                && m.restore_to.is_none()
                && m.handled.is_empty()
        );
    }

    /// A marker as written on `main` before #338: `retries[]` with `profile` as a string and
    /// `encode` instead of `request`.
    #[test]
    fn marker_with_old_retry_plan_loads() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = vp_common::nats::EventContext::for_video(
            &"01JD7W3K5Q8Z9X2M4N6P8R0T1V".parse().unwrap(),
        );
        let source = vp_common::nats::Source::new("analyzer", "t").unwrap();
        let payload: vp_common::generated::JobRetryV1 = serde_json::from_value(serde_json::json!({
            "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V", "stage": "encode", "requested_by": "x"
        }))
        .unwrap();
        let env = vp_common::nats::build_envelope(&payload, &source, &ctx).unwrap();
        let mut v = serde_json::to_value(sample()).unwrap();
        v["retries"] = serde_json::json!([{
            "command_id": "01JD7W3K5Q8Z9X2M4N6P8R0T2W", "profile": "standard",
            "encode": env, "automatic": true
        }]);
        std::fs::write(
            dir.path().join(MARKER_FILE),
            serde_json::to_vec(&v).unwrap(),
        )
        .unwrap();
        let m = IngestMarker::load(dir.path()).unwrap();
        assert_eq!(m.retries.len(), 1);
        let r = &m.retries[0];
        assert_eq!(r.profile.as_deref(), Some("standard"));
        assert_eq!(r.request.id, env.id);
        assert!(r.scheduled.is_none() && r.automatic);
        assert!(m.encode_excluded.is_none() && m.selections.is_empty());
    }

    #[test]
    fn stage_progression() {
        assert!(Stage::Done < Stage::Deciding && Stage::Deciding < Stage::EncodeRequested);
        assert!(Stage::EncodeRequested < Stage::SortRequested);
        assert!(Stage::SortRequested < Stage::DuplicateMoving);
        assert!(Stage::SortRequested.is_final());
        assert!(Stage::DuplicateMoving < Stage::DuplicateDetected);
        assert!(Stage::DuplicateDetected < Stage::Resolving && Stage::Resolving < Stage::Resolved);
        assert!(Stage::Resolving.is_final() && Stage::Resolved.is_final());
        assert!(Stage::Deciding.is_final() && Stage::DuplicateDetected.is_final());
        assert!(Stage::Created < Stage::Moved && Stage::Moved < Stage::Ingested);
        assert!(Stage::Ingested < Stage::Probed && Stage::Probed < Stage::Done);
        assert!(Stage::Done.is_final() && Stage::Rejected.is_final());
        assert!(!Stage::Rejecting.is_final() && !Stage::Created.is_final());
        assert!(!Stage::Restoring.is_final());
    }
}
