//! Ablage in die Bibliothek (Design-Doc 7.2 Schritte 6–7, 7.4, 5.8).
//!
//! [`place`] legt ein verifiziertes Ergebnis aus `staging/<id>/` in der Bibliothek ab,
//! löst Namenskollisionen ohne Überschreiben, bringt das Original aus `work/<id>/` und
//! eine ersetzte Bestandsdatei nach `trash/` und meldet alles über einen [`SortEmitter`].
//! Das Modul kennt kein NATS; Laufzeit und Consumer folgen in #125.
//!
//! **Idempotenz:** Jeder Schritt wird im Marker `staging/<id>/sort.json` festgehalten
//! (siehe [`marker`]). Ein doppeltes `verify.completed` setzt an der gespeicherten Stufe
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
pub mod relocate;
pub mod retry;
mod unorganized;

use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::Arc;

use vp_common::generated::{
    ArtistAddedV1, ArtistPrerunCompletedV1, ArtistSource, LibraryMovedV1, RejectReason,
    ServiceName, SortCompletedV1, SortFailedV1, SortRule, SortSuggestedV1, SortUnorganizedV1,
    TrashAddedV1, TrashKind, TrashPurgedV1, TrashRestoredV1, Ulid, VerifyCompletedV1, VideoId,
    VideoRejectedV1,
};
use vp_common::paths::{PathError, StorageRoot};

pub use assign::{AssignOutcome, assign};
pub use collision::free_target;
pub use marker::{
    AssignPlan, AssignStage, MovePlan, MoveStage, SortMarker, SortResult, Stage, TrashPlan,
};
pub use relocate::{MoveOutcome, move_artist, move_video};
pub use unorganized::{UnorganizedEntry, unorganized};

use crate::naming::{self, ArtistIndex, LIBRARY_EXTENSION, NameInput, Outcome, SorterConfig};
use crate::trash::{TrashEntry, TrashIndex, TrashState};

/// Eine ersetzte Bestandsdatei (`replaces_video_id`, Design-Doc 5.8).
#[derive(Debug, Clone, PartialEq)]
pub struct ReplacedFile {
    pub video_id: VideoId,
    /// Aktueller logischer Pfad der Bibliotheksdatei (aus `vp.catalog.video.get`).
    pub path: String,
}

/// Eingabe von [`place`].
#[derive(Debug, Clone)]
pub struct PlaceInput {
    /// Event-ID des `verify.completed` (Idempotenzschlüssel).
    pub event_id: Ulid,
    pub verify: VerifyCompletedV1,
    /// Nur gesetzt, wenn `verify.replaces_video_id` gesetzt ist.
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
                            artist: conv(artist.as_str().try_into())?,
                            path,
                            remuxed: None,
                            replaced_video_id,
                            result: None,
                            rule: *rule,
                            sha256: None,
                            title: conv(title.as_str().try_into())?,
                            video_id: video_id.clone(),
                            warnings: vec![],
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
                        remuxed: None,
                        replaced_video_id,
                        result: None,
                        sha256: None,
                        title: conv(title.as_str().try_into())?,
                        video_id: video_id.clone(),
                        warnings: vec![],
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
/// (`Err`): erneut aufrufen, der Marker setzt fort.
pub async fn place<E: SortEmitter>(
    input: &PlaceInput,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<PlaceOutcome, LibraryError> {
    let video_id = input.verify.video_id.clone();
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
            None => match plan(input, env) {
                Ok(m) => {
                    m.save(&staging_dir)
                        .map_err(|e| LibraryError::io("write sort marker", e))?;
                    m
                }
                Err(detail) => return fail(input, emitter, detail).await,
            },
        };
    // Ein unbrauchbarer Marker (nur durch Handarbeit möglich) wird nicht fortgesetzt.
    marker.events().map_err(LibraryError::Marker)?;

    for step in [Step::Artist, Step::Place, Step::Original, Step::Replaced] {
        match step {
            Step::Place if marker.stage < Stage::Placed => {
                let (from, mut to) = (marker.staging_path.clone(), marker.target.clone());
                move_no_overwrite(&env.storage, &from, &mut to)?.ok_or_else(|| {
                    LibraryError::io(
                        format!("staging file {from}"),
                        io::Error::from(io::ErrorKind::NotFound),
                    )
                })?;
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
    let video_id = input.verify.video_id.clone();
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
    let v = &input.verify;
    let cfg = env.config.as_ref();
    let video_id = v.video_id.0.as_str().to_owned();

    let staging_path: &str = &v.path;
    let staging_phys = conv(env.storage.to_physical(staging_path))?;
    if !staging_phys.is_file() {
        return Err(format!("staging file {staging_path} does not exist"));
    }

    let parent = v
        .inbox_relpath
        .as_ref()
        .and_then(|p| p.rsplit('/').nth(1).map(str::to_owned));
    let mut name_input = NameInput::new(&v.original_name);
    if let Some(p) = parent.as_deref() {
        name_input = name_input.with_parent(p);
    }
    let outcome = naming::analyze(name_input, cfg, &env.artists);

    let ext = staging_path
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| LIBRARY_EXTENSION.to_owned());
    let reject = matches!(outcome, Outcome::Unorganized { .. }) && !cfg.unorganized_fallback;
    let target = if reject {
        // Collisions are resolved by `move_no_overwrite` at placement time.
        let file = staging_path.rsplit('/').next().unwrap_or(staging_path);
        let target = format!("rejected/{video_id}/{file}");
        conv(env.storage.to_physical(&target))?;
        target
    } else {
        let wanted = outcome.target_path_with_ext(cfg, &ext);
        free_target(&env.storage, &wanted).map_err(|e| e.to_string())?
    };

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
    let original = if reject {
        None
    } else {
        trash_plan(
            env,
            &video_id,
            &video_id,
            TrashKind::Original,
            v.original_path.as_str(),
        )?
    };
    let replaced = match (&v.replaces_video_id, &input.replaced) {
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

    let marker = SortMarker {
        source_event_id: input.event_id.to_string(),
        video_id,
        stage: Stage::Planned,
        emitted: 0,
        staging_path: staging_path.to_owned(),
        target,
        result,
        artist_event_id: new_ulid(),
        sort_event_id: new_ulid(),
        replaced_video_id: v.replaces_video_id.as_ref().map(|i| i.0.to_string()),
        original,
        replaced,
        original_name: Some(v.original_name.to_string()),
        inbox_relpath: v.inbox_relpath.as_ref().map(|p| p.to_string()),
        verify: Some(v.clone()),
        assign: None,
        moves: Vec::new(),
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
pub(crate) mod tests;
