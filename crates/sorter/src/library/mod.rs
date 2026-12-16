//! Ablage in die Bibliothek (Design-Doc 7.2 Schritt 7, 7.3–7.4, 5.8).
//!
//! [`place`] legt eine Datei in der Bibliothek ab und löst Namenskollisionen ohne
//! Überschreiben. Quelle ist ein [`PlaceSource`]:
//!
//! - **ab v0.7** `vp.sort.requested`: die Datei liegt in `work/<id>/` und wird dort per
//!   `rename` abgelegt. Erlaubt die Quell-Probe es, packt der Sorter sie vorher verlustfrei nach
//!   MP4 um (Design-Doc 7.5, [`crate::remux`]); die umgepackte Datei `staging/<id>/remux.mp4.part`
//!   wird direkt in die Bibliothek verschoben und das Original kommt nach `trash/` (7.4). Sonst
//!   bleibt der Originalcontainer (Warnung `REMUX_SKIPPED`/`REMUX_FAILED`, nie ein Reject) und es
//!   gibt keinen Papierkorb-Eintrag. Der Marker hält SHA-256, Größe und Änderungszeit der
//!   abgelegten Datei fest (Grundlage für 7.6).
//! - **bis v0.6** `vp.verify.completed`: das kodierte Ergebnis liegt in `staging/<id>/`, das
//!   Original aus `work/<id>/` wandert nach `trash/`.
//!
//! Eine ersetzte Bestandsdatei (`replaces_video_id`) kommt in beiden Fällen nach `trash/`.
//! Danach setzt [`apply_reencode`] die kodierte Fassung an Stelle der Bibliotheksdatei ein oder
//! verwirft sie (Design-Doc 7.6, Modul [`reencode`]).
//! Alles wird über einen [`SortEmitter`] gemeldet. Das Modul kennt kein NATS.
//!
//! **Idempotenz:** Jeder Schritt wird im Marker `staging/<id>/sort.json` festgehalten
//! (siehe [`marker`]). Eine doppelte Zustellung setzt an der gespeicherten Stufe
//! fort; Events werden mit derselben ID erneut gesendet.
//!
//! **Nebenläufigkeit:** Der Sorter verarbeitet Ablagen nacheinander. Zwei gleichzeitige
//! Aufrufe von [`place`] für dieselbe Bibliothek sind nicht vorgesehen; die Prüfung vor dem
//! `rename` fängt nur Dateien ab, die von außen entstanden sind.
//!
//! **Papierkorb-Index:** Jeder Eintrag wird zusätzlich in `trash/.index/` vermerkt (siehe
//! [`crate::trash`]).
//!
//! **Papierkorb-Pfade:** `trash/<video_id>/<kind>/<datei>` mit `kind` = `original` bzw.
//! `replaced` (festgelegt im Plan von #37; Design-Doc 7.4 nennt nur `trash/<id>/`).

mod assign;
mod collision;
pub mod library_index;
pub mod marker;
pub mod reencode;
pub mod relocate;
mod rename;
pub mod retry;
mod unorganized;

use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::Arc;

use vp_common::generated::{
    ArtistAddedV1, ArtistPrerunCompletedV1, ArtistSource, LibraryMovedV1, LibraryReencodedV1,
    RejectReason, ServiceName, SortCompletedV1, SortFailedV1, SortRequestedV1, SortRule,
    SortSuggestedV1, SortUnorganizedV1, TrashAddedV1, TrashKind, TrashPurgedV1, TrashRestoredV1,
    Ulid, VerifyCompletedV1, VideoId, VideoRejectedV1,
};
use vp_common::paths::{PathError, StorageRoot};

pub use assign::{AssignOutcome, assign};
pub use collision::free_target;
pub use marker::{
    AssignPlan, AssignStage, MovePlan, MoveStage, PlacedFile, RemuxState, SortMarker, SortResult,
    Stage, TrashPlan,
};
pub use reencode::{ReencodeOutcome, apply_reencode};
pub use relocate::{MoveOutcome, MoveRequest, move_artist, move_video};
pub use rename::{RenameOutcome, rename};
pub use unorganized::{UnorganizedEntry, unorganized};

use crate::naming::{self, ArtistIndex, LIBRARY_EXTENSION, NameInput, Outcome, SorterConfig};
use crate::remux::{self, RemuxDecision, RemuxTools, ToolError};
use crate::trash::{TrashEntry, TrashIndex, TrashState};

/// Eine ersetzte Bestandsdatei (`replaces_video_id`, Design-Doc 5.8).
#[derive(Debug, Clone, PartialEq)]
pub struct ReplacedFile {
    pub video_id: VideoId,
    /// Aktueller logischer Pfad der Bibliotheksdatei (aus `vp.catalog.video.get`).
    pub path: String,
}

/// Was abgelegt wird (siehe Moduldoku).
#[derive(Debug, Clone, PartialEq)]
pub enum PlaceSource {
    /// Ab v0.7: Datei in `work/<id>/`, unverändert ablegen.
    Request(Box<SortRequestedV1>),
    /// Bis v0.6: kodiertes Ergebnis in `staging/<id>/`, Original in den Papierkorb.
    Verified(Box<VerifyCompletedV1>),
}

impl PlaceSource {
    pub fn video_id(&self) -> &VideoId {
        match self {
            Self::Request(r) => &r.video_id,
            Self::Verified(v) => &v.video_id,
        }
    }

    /// Logischer Pfad der abzulegenden Datei.
    pub fn source_path(&self) -> &str {
        match self {
            Self::Request(r) => &r.path,
            Self::Verified(v) => &v.path,
        }
    }

    pub fn original_name(&self) -> &str {
        match self {
            Self::Request(r) => &r.original_name,
            Self::Verified(v) => &v.original_name,
        }
    }

    pub fn inbox_relpath(&self) -> Option<&str> {
        match self {
            Self::Request(r) => r.inbox_relpath.as_deref().map(String::as_str),
            Self::Verified(v) => v.inbox_relpath.as_deref().map(String::as_str),
        }
    }

    pub fn replaces_video_id(&self) -> Option<&VideoId> {
        match self {
            Self::Request(r) => r.replaces_video_id.as_ref(),
            Self::Verified(v) => v.replaces_video_id.as_ref(),
        }
    }

    /// Separates Original, das nach der Ablage in den Papierkorb kommt. Bei `Request` ist das
    /// Original die Bibliotheksdatei selbst: `None`.
    pub fn original_to_trash(&self) -> Option<&str> {
        match self {
            Self::Request(_) => None,
            Self::Verified(v) => Some(&v.original_path),
        }
    }
}

/// Eingabe von [`place`].
#[derive(Debug, Clone)]
pub struct PlaceInput {
    /// Event-ID des `sort.requested` bzw. `verify.completed` (Idempotenzschlüssel).
    pub event_id: Ulid,
    pub source: PlaceSource,
    /// Nur gesetzt, wenn die Quelle `replaces_video_id` trägt.
    pub replaced: Option<ReplacedFile>,
}

/// Umgebung der Ablage. Die Konfiguration ist ein Snapshot je Ablage.
#[derive(Debug, Clone)]
pub struct LibraryEnv {
    pub storage: StorageRoot,
    pub config: Arc<SorterConfig>,
    pub artists: Arc<ArtistIndex>,
}

/// Ausgang von [`place`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceOutcome {
    /// Datei liegt in der Bibliothek (auch bei wiederholtem Aufruf).
    Placed { path: String },
    /// Kein Künstler erkannt, `unorganized_fallback` aus: Datei liegt in `rejected/<id>/`,
    /// `vp.video.rejected` (`SORT_NO_RULE`) wurde gesendet (auch bei wiederholtem Aufruf).
    Rejected { path: String },
    /// Dauerhafter Fehler; `vp.sort.failed` wurde gesendet, nichts wurde verschoben.
    Failed,
}

/// Ereignisse der Ablage (nur generierte Typen).
#[derive(Debug, Clone, PartialEq)]
pub enum SortEvent {
    ArtistAdded(ArtistAddedV1),
    /// Ergebnis des Vorlaufs (kein Video; siehe [`crate::prerun`]).
    PrerunCompleted(ArtistPrerunCompletedV1),
    Completed(SortCompletedV1),
    Unorganized(SortUnorganizedV1),
    Rejected(VideoRejectedV1),
    TrashAdded(TrashAddedV1),
    Failed(SortFailedV1),
    Suggested(SortSuggestedV1),
    Moved(LibraryMovedV1),
    /// Kodierte Fassung eingesetzt oder verworfen (7.6).
    Reencoded(LibraryReencodedV1),
    /// Aus [`crate::trash`]: Wiederherstellen und endgültiges Löschen.
    Restored(TrashRestoredV1),
    Purged(TrashPurgedV1),
}

impl SortEvent {
    /// Event-Typ nach Design-Doc 4.3 (ohne `vp.`-Präfix und Version).
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::ArtistAdded(_) => "artist.added",
            Self::PrerunCompleted(_) => "artist.prerun_completed",
            Self::Completed(_) => "sort.completed",
            Self::Unorganized(_) => "sort.unorganized",
            Self::Rejected(_) => "video.rejected",
            Self::TrashAdded(_) => "trash.added",
            Self::Failed(_) => "sort.failed",
            Self::Suggested(_) => "sort.suggested",
            Self::Moved(_) => "library.moved",
            Self::Reencoded(_) => "library.reencoded",
            Self::Restored(_) => "trash.restored",
            Self::Purged(_) => "trash.purged",
        }
    }

    /// Payload als JSON (z. B. zur Schema-Prüfung).
    pub fn to_value(&self) -> serde_json::Value {
        let v = match self {
            Self::ArtistAdded(e) => serde_json::to_value(e),
            Self::PrerunCompleted(e) => serde_json::to_value(e),
            Self::Completed(e) => serde_json::to_value(e),
            Self::Unorganized(e) => serde_json::to_value(e),
            Self::Rejected(e) => serde_json::to_value(e),
            Self::TrashAdded(e) => serde_json::to_value(e),
            Self::Failed(e) => serde_json::to_value(e),
            Self::Suggested(e) => serde_json::to_value(e),
            Self::Moved(e) => serde_json::to_value(e),
            Self::Reencoded(e) => serde_json::to_value(e),
            Self::Restored(e) => serde_json::to_value(e),
            Self::Purged(e) => serde_json::to_value(e),
        };
        v.expect("generated event types always serialize")
    }
}

/// Ein Event mit fester ID. Wiederholtes Senden verwendet dieselbe ID.
#[derive(Debug, Clone, PartialEq)]
pub struct SortEnvelope {
    pub id: Ulid,
    /// Command oder Event, das die Sendung ausgelöst hat (`verify.completed`, `artist.prerun`, …).
    pub causation_id: Ulid,
    /// `None` bei Events ohne Video (Vorlauf, Import).
    pub video_id: Option<VideoId>,
    pub event: SortEvent,
}

/// Senden eines Events ist gescheitert (vorübergehend; die Ablage wird erneut zugestellt).
#[derive(Debug, thiserror::Error)]
#[error("emit failed: {0}")]
pub struct EmitError(pub String);

/// Ziel der Events. #125 implementiert das über den `Publisher` (gleiche ID → `republish`).
pub trait SortEmitter: Sync {
    fn emit(&self, event: &SortEnvelope) -> impl Future<Output = Result<(), EmitError>> + Send;
}

/// Sammelt Events im Speicher (Tests).
#[derive(Debug, Default)]
pub struct MemoryEmitter {
    sent: std::sync::Mutex<Vec<SortEnvelope>>,
    fail_after: std::sync::Mutex<Option<usize>>,
}

impl MemoryEmitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lässt nach `n` weiteren erfolgreichen Sendungen jede weitere scheitern (Fehler-Injektion).
    pub fn fail_after(&self, n: usize) {
        *self.fail_after.lock().unwrap() = Some(n);
    }

    pub fn clear_failure(&self) {
        *self.fail_after.lock().unwrap() = None;
    }

    pub fn sent(&self) -> Vec<SortEnvelope> {
        self.sent.lock().unwrap().clone()
    }
}

impl SortEmitter for MemoryEmitter {
    async fn emit(&self, event: &SortEnvelope) -> Result<(), EmitError> {
        {
            let mut limit = self.fail_after.lock().unwrap();
            if let Some(n) = limit.as_mut() {
                if *n == 0 {
                    return Err(EmitError("injected failure".into()));
                }
                *n -= 1;
            }
        }
        self.sent.lock().unwrap().push(event.clone());
        Ok(())
    }
}

/// Vorübergehende Fehler; die Ablage wird erneut zugestellt und setzt am Marker fort.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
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
    #[error(
        "sort marker of video {video_id} belongs to event {existing}, not {incoming}; not placing"
    )]
    Conflict {
        video_id: String,
        existing: String,
        incoming: String,
    },
    #[error("invalid sort marker: {0}")]
    Marker(String),
    /// ffmpeg/ffprobe cannot be started: transient, the sort is redelivered (design doc 7.5).
    #[error("remux tool unavailable: {0}")]
    Tool(String),
}

impl LibraryError {
    fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

/// Schritt der Ablage, zu dem ein Event gehört.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Remux,
    Artist,
    Place,
    Original,
    Replaced,
}

fn conv<T, E: std::fmt::Display>(r: Result<T, E>) -> Result<T, String> {
    r.map_err(|e| e.to_string())
}

fn ulid(s: &str) -> Result<Ulid, String> {
    conv(Ulid::try_from(s))
}

fn new_ulid() -> String {
    ulid::Ulid::generate().to_string()
}

impl SortMarker {
    /// Alle Events der Ablage in Sendereihenfolge, mit festen IDs.
    fn events(&self) -> Result<Vec<(Step, SortEnvelope)>, String> {
        let video_id = VideoId(ulid(&self.video_id)?);
        let causation_id = ulid(&self.source_event_id)?;
        let env = |id: &str, event| -> Result<SortEnvelope, String> {
            Ok(SortEnvelope {
                id: ulid(id)?,
                causation_id: causation_id.clone(),
                video_id: Some(video_id.clone()),
                event,
            })
        };
        let replaced_video_id = match &self.replaced_video_id {
            Some(id) => Some(VideoId(ulid(id)?)),
            None => None,
        };
        let path = conv(vp_common::generated::LogicalPath::try_from(
            self.target.as_str(),
        ))?;
        // From v0.7 on (marker made from `sort.requested`) the completion events carry the
        // metadata of the placed file; older markers keep the v0.6 shape.
        let (remuxed, sha256, result, warnings) = match &self.request {
            Some(r) => {
                let (remuxed, result, warning) = match &self.remux {
                    Some(RemuxState::Done { result, .. }) => (true, (**result).clone(), None),
                    Some(RemuxState::Skipped { reason }) => (
                        false,
                        r.source_probe.clone(),
                        Some(("REMUX_SKIPPED", reason)),
                    ),
                    Some(RemuxState::Failed { detail }) => (
                        false,
                        r.source_probe.clone(),
                        Some(("REMUX_FAILED", detail)),
                    ),
                    _ => (false, r.source_probe.clone(), None),
                };
                let warnings = match warning {
                    Some((code, message)) => vec![vp_common::generated::Warning {
                        code: conv(code.try_into())?,
                        message: conv(message.as_str().try_into())?,
                    }],
                    None => vec![],
                };
                (
                    Some(remuxed),
                    match &self.sha256 {
                        Some(h) => Some(conv(vp_common::generated::Sha256::try_from(h.as_str()))?),
                        None => None,
                    },
                    Some(result),
                    warnings,
                )
            }
            None => (None, None, None, vec![]),
        };

        let mut out = Vec::new();
        match &self.result {
            SortResult::Sorted {
                artist,
                title,
                rule,
                add_artist_match_key,
            } => {
                if let Some(key) = add_artist_match_key {
                    out.push((
                        Step::Artist,
                        env(
                            &self.artist_event_id,
                            SortEvent::ArtistAdded(ArtistAddedV1 {
                                aliases: None,
                                match_key: conv(key.as_str().try_into())?,
                                name: conv(artist.as_str().try_into())?,
                                source: ArtistSource::Separator,
                            }),
                        )?,
                    ));
                }
                out.push((
                    Step::Place,
                    env(
                        &self.sort_event_id,
                        SortEvent::Completed(SortCompletedV1 {
                            artist: Some(conv(artist.as_str().try_into())?),
                            path,
                            remuxed,
                            replaced_video_id,
                            result,
                            rule: *rule,
                            sha256,
                            title: conv(title.as_str().try_into())?,
                            video_id: video_id.clone(),
                            warnings,
                        }),
                    )?,
                ));
            }
            SortResult::Unorganized { title } => out.push((
                Step::Place,
                env(
                    &self.sort_event_id,
                    SortEvent::Unorganized(SortUnorganizedV1 {
                        path,
                        remuxed,
                        replaced_video_id,
                        result,
                        sha256,
                        title: conv(title.as_str().try_into())?,
                        video_id: video_id.clone(),
                        warnings,
                    }),
                )?,
            )),
            SortResult::Rejected { detail } => {
                let original_name = self
                    .original_name
                    .as_deref()
                    .ok_or("rejected marker without original_name")?;
                out.push((
                    Step::Place,
                    env(
                        &self.sort_event_id,
                        SortEvent::Rejected(VideoRejectedV1 {
                            detail: Some(detail.clone()),
                            inbox_relpath: match &self.inbox_relpath {
                                Some(p) => Some(conv(p.as_str().try_into())?),
                                None => None,
                            },
                            original_name: conv(original_name.try_into())?,
                            path,
                            reason: RejectReason::SortNoRule,
                            service: ServiceName::Sorter,
                            video_id: video_id.clone(),
                        }),
                    )?,
                ));
            }
        }
        for (step, kind, plan) in [
            (Step::Original, TrashKind::Original, &self.original),
            (Step::Replaced, TrashKind::Replaced, &self.replaced),
        ] {
            let Some(plan) = plan.as_ref().filter(|p| !p.skipped) else {
                continue;
            };
            out.push((
                step,
                env(
                    &plan.event_id,
                    SortEvent::TrashAdded(TrashAddedV1 {
                        kind,
                        original_path: conv(plan.from.as_str().try_into())?,
                        path: conv(plan.to.as_str().try_into())?,
                        size_bytes: plan.size_bytes,
                        trash_id: ulid(&plan.trash_id)?,
                        video_id: Some(VideoId(ulid(&plan.video_id)?)),
                    }),
                )?,
            ));
        }
        Ok(out)
    }
}

/// Legt ein verifiziertes Ergebnis in der Bibliothek ab (siehe Moduldoku).
///
/// Dauerhafte Fehler beim Planen (Staging-Datei fehlt, unbrauchbare Namen) ergeben
/// `vp.sort.failed` und [`PlaceOutcome::Failed`]. Alles andere ist vorübergehend
/// (`Err`): erneut aufrufen, der Marker setzt fort. Das gilt auch, wenn ffmpeg nicht startet
/// ([`LibraryError::Tool`]); ein gescheiterter Remux dagegen legt das Original ab.
pub async fn place<T: RemuxTools, E: SortEmitter>(
    input: &PlaceInput,
    env: &LibraryEnv,
    tools: &T,
    emitter: &E,
) -> Result<PlaceOutcome, LibraryError> {
    let video_id = input.source.video_id().clone();
    let staging_dir = env
        .storage
        .to_physical(&format!("staging/{}", video_id.0.as_str()))?;
    let source_event_id = input.event_id.as_str();

    let mut marker =
        match SortMarker::load(&staging_dir).map_err(|e| LibraryError::Marker(e.to_string()))? {
            Some(m) if m.source_event_id != source_event_id => {
                tracing::warn!(video_id = %video_id.0.as_str(), existing = %m.source_event_id,
                incoming = %source_event_id, "sort marker belongs to another event; not placing");
                return Err(LibraryError::Conflict {
                    video_id: video_id.0.to_string(),
                    existing: m.source_event_id,
                    incoming: source_event_id.to_owned(),
                });
            }
            Some(m) => m,
            None => {
                // Planning may hash a large file: keep it off the async executor.
                let (plan_input, plan_env) = (input.clone(), env.clone());
                let planned = tokio::task::spawn_blocking(move || plan(&plan_input, &plan_env))
                    .await
                    .map_err(|e| LibraryError::io("plan task", io::Error::other(e)))?;
                match planned {
                    Ok(m) => {
                        std::fs::create_dir_all(&staging_dir)
                            .map_err(|e| LibraryError::io("create staging directory", e))?;
                        m.save(&staging_dir)
                            .map_err(|e| LibraryError::io("write sort marker", e))?;
                        m
                    }
                    Err(detail) => return fail(input, emitter, detail).await,
                }
            }
        };
    // Ein unbrauchbarer Marker (nur durch Handarbeit möglich) wird nicht fortgesetzt.
    marker.events().map_err(LibraryError::Marker)?;

    for step in [
        Step::Remux,
        Step::Artist,
        Step::Place,
        Step::Original,
        Step::Replaced,
    ] {
        match step {
            Step::Remux if marker.stage < Stage::Remuxed => {
                remux_step(env, tools, &mut marker).await?;
                marker.stage = Stage::Remuxed;
                save(&marker, &staging_dir)?;
            }
            Step::Place if marker.stage < Stage::Placed => {
                let (from, mut to) = (marker.source_path.clone(), marker.target.clone());
                move_no_overwrite(&env.storage, &from, &mut to)?.ok_or_else(|| {
                    LibraryError::io(
                        format!("source file {from}"),
                        io::Error::from(io::ErrorKind::NotFound),
                    )
                })?;
                marker.placed = Some(stat_placed(&env.storage, &to)?);
                marker.target = to;
                marker.stage = Stage::Placed;
                save(&marker, &staging_dir)?;
            }
            Step::Original if marker.stage < Stage::OriginalTrashed => {
                trash(&env.storage, TrashKind::Original, marker.original.as_mut())?;
                marker.stage = Stage::OriginalTrashed;
                save(&marker, &staging_dir)?;
            }
            Step::Replaced if marker.stage < Stage::ReplacedTrashed => {
                trash(&env.storage, TrashKind::Replaced, marker.replaced.as_mut())?;
                marker.stage = Stage::ReplacedTrashed;
                save(&marker, &staging_dir)?;
            }
            _ => {}
        }
        // Nach dem Verschieben neu bauen: Pfade können sich geändert haben.
        let events = marker.events().map_err(LibraryError::Marker)?;
        for (i, (s, ev)) in events.iter().enumerate() {
            if *s == step && i >= marker.emitted {
                emitter.emit(ev).await?;
                marker.emitted = i + 1;
                save(&marker, &staging_dir)?;
            }
        }
    }
    if marker.stage != Stage::Done {
        marker.stage = Stage::Done;
        save(&marker, &staging_dir)?;
    }
    Ok(match marker.result {
        SortResult::Rejected { .. } => PlaceOutcome::Rejected {
            path: marker.target,
        },
        _ => PlaceOutcome::Placed {
            path: marker.target,
        },
    })
}

/// Runs a planned remux (7.5). Afterwards the marker names the file to place:
///
/// - success: `staging/<id>/remux.mp4.part`; the original in `work/` is queued for the trash;
/// - failed remux or check: the original with its own extension (`REMUX_FAILED`), no reject;
/// - tool not startable: `Err`, nothing changes (redelivery).
///
/// The caller saves the marker (with the new stage) in one write, so a crash before that point
/// simply repeats the remux and replaces the own `.part` file.
async fn remux_step<T: RemuxTools>(
    env: &LibraryEnv,
    tools: &T,
    marker: &mut SortMarker,
) -> Result<(), LibraryError> {
    let Some(RemuxState::Planned {
        spec,
        fallback_target,
    }) = marker.remux.clone()
    else {
        return Ok(());
    };
    let Some(request) = marker.request.clone() else {
        return Err(LibraryError::Marker("remux planned without request".into()));
    };
    let video_id = marker.video_id.clone();
    let src = env.storage.to_physical(&marker.source_path)?;
    let part_path = format!("staging/{video_id}/remux.mp4.part");
    let part = env.storage.to_physical(&part_path)?;
    match remux::remux_and_check(tools, &src, &part, &spec, &request.source_probe).await {
        Ok(done) => {
            tracing::info!(%video_id, "remuxed to mp4");
            marker.original = trash_plan(
                env,
                &video_id,
                &video_id,
                TrashKind::Original,
                &marker.source_path,
            )
            .map_err(LibraryError::Marker)?;
            marker.sha256 = Some(done.sha256.clone());
            marker.remux = Some(RemuxState::Done {
                sha256: done.sha256,
                result: Box::new(done.result),
            });
            marker.source_path = part_path;
        }
        Err(ToolError::Failed(detail)) => {
            tracing::warn!(%video_id, %detail, "remux failed; placing the original");
            marker.sha256 =
                match &request.sha256 {
                    Some(h) => Some(h.to_string()),
                    None => {
                        let hashed = tokio::task::spawn_blocking(move || hash_file(&src))
                            .await
                            .map_err(|e| LibraryError::io("hash task", io::Error::other(e)))?;
                        Some(hashed.map_err(|e| {
                            LibraryError::io(format!("hash {}", marker.source_path), e)
                        })?)
                    }
                };
            marker.remux = Some(RemuxState::Failed { detail });
            marker.target = fallback_target;
        }
        Err(ToolError::Unavailable(detail)) => {
            tracing::warn!(%video_id, %detail, "remux tools unavailable; will retry");
            return Err(LibraryError::Tool(detail));
        }
    }
    Ok(())
}

/// Size and mtime of the file just placed (`rename` keeps the mtime).
fn stat_placed(storage: &StorageRoot, logical: &str) -> Result<PlacedFile, LibraryError> {
    let meta = std::fs::metadata(storage.to_physical(logical)?)
        .map_err(|e| LibraryError::io(format!("stat {logical}"), e))?;
    let mtime_unix_ns = meta
        .modified()
        .map_err(|e| LibraryError::io(format!("mtime of {logical}"), e))
        .map(|t| match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
            Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
        })?;
    Ok(PlacedFile {
        size_bytes: meta.len(),
        mtime_unix_ns,
    })
}

/// SHA-256 (lowercase hex) of a file, streaming with a 1 MiB buffer.
pub(crate) fn hash_file(path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn save(marker: &SortMarker, dir: &Path) -> Result<(), LibraryError> {
    marker
        .save(dir)
        .map_err(|e| LibraryError::io("write sort marker", e))
}

async fn fail<E: SortEmitter>(
    input: &PlaceInput,
    emitter: &E,
    detail: String,
) -> Result<PlaceOutcome, LibraryError> {
    let video_id = input.source.video_id().clone();
    tracing::error!(video_id = %video_id.0.as_str(), %detail, "sort failed");
    let event = SortFailedV1 {
        detail: Some(detail),
        error: "sort_failed"
            .try_into()
            .expect("non-empty literal is a valid error"),
        video_id: video_id.clone(),
    };
    emitter
        .emit(&SortEnvelope {
            id: ulid(&new_ulid()).expect("generated ulid is valid"),
            causation_id: input.event_id.clone(),
            video_id: Some(video_id),
            event: SortEvent::Failed(event),
        })
        .await?;
    Ok(PlaceOutcome::Failed)
}

/// Plant die Ablage: Analyse, freier Zielpfad, Papierkorb-Ziele, Event-IDs.
/// `Err` = dauerhafter Fehler (Text für `vp.sort.failed`).
fn plan(input: &PlaceInput, env: &LibraryEnv) -> Result<SortMarker, String> {
    let src = &input.source;
    let cfg = env.config.as_ref();
    let video_id = src.video_id().0.as_str().to_owned();

    let source_path: &str = src.source_path();
    let source_phys = conv(env.storage.to_physical(source_path))?;
    if !source_phys.is_file() {
        return Err(format!("source file {source_path} does not exist"));
    }

    let parent = src
        .inbox_relpath()
        .and_then(|p| p.rsplit('/').nth(1).map(str::to_owned));
    let mut name_input = NameInput::new(src.original_name());
    if let Some(p) = parent.as_deref() {
        name_input = name_input.with_parent(p);
    }
    let outcome = naming::analyze(name_input, cfg, &env.artists);

    let source_ext = source_path
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| LIBRARY_EXTENSION.to_owned());
    let reject = matches!(outcome, Outcome::Unorganized { .. }) && !cfg.unorganized_fallback;

    // 7.5: decide about the remux (v0.7 requests only; a sort reject keeps the file untouched).
    let mut ext = source_ext.clone();
    let mut remux = None;
    let mut remux_planned = false;
    if let (PlaceSource::Request(r), false) = (src, reject) {
        let state = match remux::decide(&r.source_probe, &source_ext, cfg.remux_to_mp4) {
            RemuxDecision::NotNeeded => {
                ext = LIBRARY_EXTENSION.to_owned();
                RemuxState::NotNeeded
            }
            RemuxDecision::Disabled => RemuxState::Disabled,
            RemuxDecision::Keep { reason } => RemuxState::Skipped { reason },
            RemuxDecision::Remux(spec) => {
                ext = LIBRARY_EXTENSION.to_owned();
                remux_planned = true;
                // Filled below, once the outcome with the original extension is known.
                RemuxState::Planned {
                    spec,
                    fallback_target: String::new(),
                }
            }
        };
        remux = Some(state);
    }
    let target = if reject {
        // Collisions are resolved by `move_no_overwrite` at placement time.
        let file = source_path.rsplit('/').next().unwrap_or(source_path);
        let target = format!("rejected/{video_id}/{file}");
        conv(env.storage.to_physical(&target))?;
        target
    } else {
        let wanted = outcome.target_path_with_ext(cfg, &ext);
        free_target(&env.storage, &wanted).map_err(|e| e.to_string())?
    };

    if let (
        true,
        Some(RemuxState::Planned {
            fallback_target, ..
        }),
    ) = (remux_planned, &mut remux)
    {
        let wanted = outcome.target_path_with_ext(cfg, &source_ext);
        *fallback_target = free_target(&env.storage, &wanted).map_err(|e| e.to_string())?;
    }

    let result = match &outcome {
        Outcome::Sorted {
            artist,
            title,
            rule,
            new_artist,
            ..
        } => SortResult::Sorted {
            artist: artist.clone(),
            title: title.clone(),
            rule: match rule {
                naming::Rule::Separator => SortRule::Separator,
                naming::Rule::ArtistList => SortRule::ArtistList,
                naming::Rule::ParentFolder => SortRule::ParentFolder,
                naming::Rule::Manual => SortRule::Manual,
            },
            add_artist_match_key: (*new_artist && cfg.auto_add_artists_from_separator)
                .then(|| naming::fold(artist, cfg.matching)),
        },
        Outcome::Unorganized { name } if reject => SortResult::Rejected {
            detail: format!("no artist recognised and unorganized_fallback is disabled: {name}"),
        },
        Outcome::Unorganized { name } => SortResult::Unorganized {
            title: name.clone(),
        },
    };

    // A sort reject keeps the original in place and leaves any replaced library file alone:
    // nothing is trashed, so a later retry still has everything.
    let original = match src.original_to_trash() {
        Some(path) if !reject => trash_plan(env, &video_id, &video_id, TrashKind::Original, path)?,
        _ => None,
    };
    let replaced = match (src.replaces_video_id(), &input.replaced) {
        _ if reject => None,
        (Some(_), Some(r)) => trash_plan(
            env,
            r.video_id.0.as_str(),
            r.video_id.0.as_str(),
            TrashKind::Replaced,
            &r.path,
        )?,
        (Some(id), None) => {
            tracing::warn!(video_id = %video_id, replaces = %id.0.as_str(),
                "replaced file unknown; only the new file is placed");
            None
        }
        _ => None,
    };

    // SHA-256 of the file as it will sit in the library. A reject keeps the file in
    // `rejected/` and a retry plans again, so nothing is hashed for it.
    let sha256 = match src {
        PlaceSource::Request(r) => match &r.sha256 {
            // A remux hashes the remuxed file instead (set when the remux is done).
            _ if remux_planned => None,
            Some(h) => Some(h.to_string()),
            None if reject => None,
            None => Some(hash_file(&source_phys).map_err(|e| format!("hash {source_path}: {e}"))?),
        },
        PlaceSource::Verified(v) => Some(v.sha256.to_string()),
    };

    let marker = SortMarker {
        source_event_id: input.event_id.to_string(),
        video_id,
        stage: Stage::Planned,
        emitted: 0,
        source_path: source_path.to_owned(),
        target,
        result,
        artist_event_id: new_ulid(),
        sort_event_id: new_ulid(),
        replaced_video_id: src.replaces_video_id().map(|i| i.0.to_string()),
        original,
        replaced,
        original_name: Some(src.original_name().to_owned()),
        inbox_relpath: src.inbox_relpath().map(str::to_owned),
        verify: match src {
            PlaceSource::Verified(v) => Some(v.as_ref().clone()),
            PlaceSource::Request(_) => None,
        },
        request: match src {
            PlaceSource::Request(r) => Some(r.as_ref().clone()),
            PlaceSource::Verified(_) => None,
        },
        sha256,
        placed: None,
        remux,
        assign: None,
        moves: Vec::new(),
        reencodes: Vec::new(),
    };
    // Alle Werte müssen in die generierten Typen passen, sonst scheitert die Ablage jetzt
    // und nicht erst nach dem Verschieben.
    marker.events()?;
    Ok(marker)
}

/// Papierkorb-Ziel `trash/<video_id>/<kind>/<datei>` für `from`. `None`, wenn die Datei
/// nicht (mehr) existiert (Warnung, nichts erfunden).
fn trash_plan(
    env: &LibraryEnv,
    trash_dir_id: &str,
    video_id: &str,
    kind: TrashKind,
    from: &str,
) -> Result<Option<TrashPlan>, String> {
    let phys = conv(env.storage.to_physical(from))?;
    let Ok(meta) = std::fs::metadata(&phys) else {
        tracing::warn!(
            video_id,
            path = from,
            ?kind,
            "file to trash is missing; skipped"
        );
        return Ok(None);
    };
    let file = from.rsplit('/').next().unwrap_or(from);
    let sub = match kind {
        TrashKind::Original => "original",
        TrashKind::Replaced => "replaced",
        TrashKind::DiscardedDuplicate => "discarded_duplicate",
        TrashKind::Reject => "reject",
    };
    let to = format!("trash/{trash_dir_id}/{sub}/{file}");
    conv(env.storage.to_physical(&to))?;
    Ok(Some(TrashPlan {
        event_id: new_ulid(),
        trash_id: new_ulid(),
        video_id: video_id.to_owned(),
        from: from.to_owned(),
        to,
        size_bytes: meta.len(),
        skipped: false,
    }))
}

/// Verschiebt den geplanten Papierkorb-Eintrag (idempotent) und legt ihn im Papierkorb-Index an
/// (vor dem Senden von `trash.added`; ein vorhandener Eintrag bleibt unberührt).
fn trash(
    storage: &StorageRoot,
    kind: TrashKind,
    plan: Option<&mut TrashPlan>,
) -> Result<(), LibraryError> {
    let Some(plan) = plan else { return Ok(()) };
    let (from, mut to) = (plan.from.clone(), plan.to.clone());
    match move_no_overwrite(storage, &from, &mut to)? {
        Some(()) => plan.to = to,
        None => {
            tracing::warn!(path = %from, "file to trash vanished; no trash event");
            plan.skipped = true;
        }
    }
    if !plan.skipped {
        let entry = TrashEntry {
            trash_id: plan.trash_id.clone(),
            video_id: plan.video_id.clone(),
            kind,
            path: plan.to.clone(),
            original_path: plan.from.clone(),
            size_bytes: plan.size_bytes,
            added_at: crate::trash::now_secs(),
            added_event_id: plan.event_id.clone(),
            // `trash.added` sendet der Marker von `place` selbst.
            added_emitted: true,
            command_id: None,
            state: TrashState::InTrash,
        };
        TrashIndex::new(storage)
            .create_if_absent(&entry)
            .map_err(|e| LibraryError::io(format!("write trash index {}", plan.trash_id), e))?;
    }
    Ok(())
}

/// Verschiebt `from` nach `to` per `rename`, ohne etwas zu überschreiben.
///
/// - Quelle fehlt, Ziel existiert → bereits erledigt (Wiederanlauf), `Some(())`.
/// - Quelle fehlt, Ziel fehlt → `None`.
/// - Ziel belegt (von außen entstanden) → nächster freier Name, `to` wird angepasst.
fn move_no_overwrite(
    storage: &StorageRoot,
    from: &str,
    to: &mut String,
) -> Result<Option<()>, LibraryError> {
    let src = storage.to_physical(from)?;
    let dst = storage.to_physical(to)?;
    let src_exists = exists(&src, from)?;
    let dst_exists = exists(&dst, to)?;
    match (src_exists, dst_exists) {
        (false, true) => return Ok(Some(())),
        (false, false) => return Ok(None),
        (true, true) => {
            *to = free_target(storage, to)?;
        }
        (true, false) => {}
    }
    let dst = storage.to_physical(to)?;
    if let Some(dir) = dst.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| LibraryError::io(format!("create directory for {to}"), e))?;
    }
    // Kein Kopieren bei EXDEV: alle Ordner liegen im selben Dateisystem (Design-Doc 3.3).
    std::fs::rename(&src, &dst)
        .map_err(|e| LibraryError::io(format!("rename {from} -> {to}"), e))?;
    Ok(Some(()))
}

/// Ergebnis von [`move_strict`].
enum StrictMove {
    Moved,
    /// Quelle fehlt, Ziel existiert: ein früherer Aufruf hat verschoben (Absturz vor dem
    /// Marker-Update).
    AlreadyDone,
    SourceMissing,
    /// Ziel durch eine andere Datei belegt (logischer Pfad der belegenden Datei).
    TargetTaken(String),
}

/// Verschiebt `from` nach exakt `to` per atomarem `rename`, ohne Suffix und ohne zu
/// überschreiben (strikte Namen, siehe [`collision::strict_conflict`]).
fn move_strict(storage: &StorageRoot, from: &str, to: &str) -> Result<StrictMove, LibraryError> {
    let Some(src) = collision::resolve_on_disk(storage, from)? else {
        return Ok(if collision::resolve_on_disk(storage, to)?.is_some() {
            StrictMove::AlreadyDone
        } else {
            StrictMove::SourceMissing
        });
    };
    if let Some(taken) = collision::strict_conflict(storage, from, to)? {
        return Ok(StrictMove::TargetTaken(taken));
    }
    let dst = storage.to_physical(to)?;
    if let Some(dir) = dst.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| LibraryError::io(format!("create directory for {to}"), e))?;
    }
    std::fs::rename(&src, &dst)
        .map_err(|e| LibraryError::io(format!("rename {from} -> {to}"), e))?;
    Ok(StrictMove::Moved)
}

/// Feste Event-ID einer Ablehnung (`vp.sort.failed`), abgeleitet aus der Command-ID: eine
/// erneute Zustellung sendet dasselbe Event noch einmal (JetStream-Dedupe).
fn failed_event_id(command: &Ulid) -> Result<Ulid, String> {
    let base = ::ulid::Ulid::from_string(command.as_str()).map_err(|e| e.to_string())?;
    ulid(&::ulid::Ulid::from(u128::from(base) ^ 0xFA11).to_string())
}

fn exists(path: &Path, logical: &str) -> Result<bool, LibraryError> {
    path.symlink_metadata()
        .map(|_| true)
        .or_else(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(e)
            }
        })
        .map_err(|e| LibraryError::io(format!("stat {logical}"), e))
}

#[cfg(test)]
mod remux_tests;
#[cfg(test)]
mod rename_tests;
#[cfg(test)]
pub(crate) mod tests;
