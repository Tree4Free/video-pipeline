//! Laufzeit des Sorters: Künstlerliste laden und aktuell halten, `vp.sort.requested` (ab v0.7)
//! und `vp.verify.completed` (bis v0.6) ablegen sowie kodierte Fassungen einsetzen
//! (`vp.verify.completed` mit `source_sha256`, Design-Doc 4.3, 7.2–7.4, 7.6).

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use vp_common::generated::{
    ArtistAddedV1, ArtistAliasAddedV1, ArtistAliasRemovedV1, ArtistImportV1, ArtistMergedV1,
    ArtistPrerunV1, ArtistRemovedV1, ArtistRenamedV1, ArtistSource, CatalogVideoGetRequestV1,
    DuplicateResolveV1, Envelope, JobRetryV1, JobStage, LibraryMovedV1Reason, LibraryRenameV1,
    RejectTrashV1, SortAssignV1, SortRequestedV1, SorterConfig as GeneratedConfig, TrashPurgeV1,
    TrashRestoreV1, Ulid, VerifyCompletedV1, VideoId,
};
use vp_common::message::Message;
use vp_common::nats::{
    ConsumerSpec, DEFAULT_QUERY_TIMEOUT, HandlerError, Incoming, MemoryProcessedStore,
    NatsQueryClient, QueryClient, get_or_create_consumer, is_connected, run_consumer_gated,
    subscribe_broadcast,
};
use vp_common::paths::StorageRoot;
use vp_common::runtime::{HealthHandle, Runtime};

use crate::artists_cache::{ArtistCache, ArtistEvent};
use crate::emit::NatsSortEmitter;
use crate::library::{
    EmitError, LibraryEnv, LibraryError, PlaceInput, PlaceSource, ReplacedFile, SortEmitter,
    SortEnvelope, SortEvent, apply_reencode, assign, move_artist, place, rename, retry,
    unorganized,
};
use crate::naming::{SorterConfig, fold};
use crate::prerun::{self, ScannedFile};
use crate::remux::{FfmpegTools, RemuxTools};
use crate::resort;
use crate::trash::{self, TrashError};

/// Serialisiert Ablage, Zuordnung und Umbenennen, damit die Kollisionsprüfung ohne Wettlauf bleibt.
///
/// Invariant: every handler that writes or reads sort markers (placing, assigning, retrying,
/// suggesting on a new artist) holds this lock. Otherwise a `vp.artist.added` broadcast could scan
/// `_Unsortiert` while a video is still being placed (marker below `Done`) and the suggestion
/// would be lost for good.
pub type SerialLock = Arc<tokio::sync::Mutex<()>>;

/// How often the connection state is checked for a reconnect.
const RECONNECT_POLL: Duration = Duration::from_millis(500);
const LOAD_BACKOFF_START: Duration = Duration::from_secs(1);
const LOAD_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Abstand der Auto-Leeren-Prüfung des Papierkorbs.
const AUTO_PURGE_INTERVAL: Duration = Duration::from_secs(3600);

/// Reicht Events an den eigentlichen Emitter und übernimmt neue Künstler sofort in den Cache.
struct CachingEmitter<'a, E> {
    inner: &'a E,
    cache: &'a ArtistCache,
}

impl<E: SortEmitter> SortEmitter for CachingEmitter<'_, E> {
    async fn emit(&self, event: &SortEnvelope) -> Result<(), EmitError> {
        self.inner.emit(event).await?;
        if let SortEvent::ArtistAdded(a) = &event.event {
            self.cache.apply(&ArtistEvent::Added(a.clone()));
        }
        Ok(())
    }
}

/// Bestandsdatei, die ein Ergebnis ersetzt (`replaces_video_id`), über `vp.catalog.video.get`.
/// Unbekanntes Video oder fehlender Pfad: nichts zu ersetzen.
async fn replaced_file<Q: QueryClient>(
    replaces: Option<&VideoId>,
    queries: &Q,
) -> Result<Option<ReplacedFile>, HandlerError> {
    let Some(old) = replaces else {
        return Ok(None);
    };
    let id = old.0.to_string();
    match queries
        .request(&CatalogVideoGetRequestV1 {
            video_id: old.clone(),
        })
        .await
    {
        Ok(video) => match video.stored_path {
            Some(path) => Ok(Some(ReplacedFile {
                video_id: old.clone(),
                path: path.to_string(),
            })),
            None => {
                tracing::warn!(replaced = %id, "replaced video has no stored path; nothing to replace");
                Ok(None)
            }
        },
        Err(e) if e.is_not_found() => {
            tracing::warn!(replaced = %id, "replaced video unknown to catalog; nothing to replace");
            Ok(None)
        }
        Err(e) if e.is_retryable() => Err(HandlerError::Retry(format!("video.get {id}: {e}"))),
        Err(e) => Err(HandlerError::Permanent(format!("video.get {id}: {e}"))),
    }
}

/// Places `source` (shared by `sort.requested`, `verify.completed` and retries) and maps
/// library errors to handler errors.
#[allow(clippy::too_many_arguments)]
async fn place_source<Q: QueryClient, T: RemuxTools, E: SortEmitter>(
    envelope: &Envelope,
    source: PlaceSource,
    queries: &Q,
    tools: &T,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let video_id = source.video_id().0.to_string();
    let replaced = replaced_file(source.replaces_video_id(), queries).await?;
    let env = LibraryEnv {
        storage: storage.clone(),
        config: Arc::new(SorterConfig::from(config)),
        artists: cache.snapshot(),
    };
    let input = PlaceInput {
        event_id: envelope.id.clone(),
        source,
        replaced,
    };
    let emitter = CachingEmitter {
        inner: emitter,
        cache,
    };
    match place(&input, &env, tools, &emitter).await {
        Ok(outcome) => {
            tracing::info!(%video_id, ?outcome, "sort finished");
            Ok(())
        }
        Err(e @ LibraryError::Conflict { .. }) => {
            tracing::error!(%video_id, error = %e, "sort marker conflict");
            Err(HandlerError::Permanent(format!("{video_id}: {e}")))
        }
        Err(e) => {
            tracing::warn!(%video_id, error = %e, "sort failed temporarily; will retry");
            Err(HandlerError::Retry(format!("{video_id}: {e}")))
        }
    }
}

/// Handles a `vp.sort.requested` (from v0.7): places the file from `work/<id>/` as it is.
/// Free function so it is testable without NATS.
#[allow(clippy::too_many_arguments)]
pub async fn handle_sort_request<Q: QueryClient, T: RemuxTools, E: SortEmitter>(
    envelope: &Envelope,
    request: SortRequestedV1,
    queries: &Q,
    tools: &T,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let source = PlaceSource::Request(Box::new(request));
    place_source(
        envelope, source, queries, tools, emitter, storage, config, cache,
    )
    .await
}

/// Handles a `vp.verify.completed`. Free function so it is testable without NATS.
///
/// With `source_sha256` the event belongs to the v0.7 re-encode flow (7.6): the encoded file
/// replaces the library file, or is discarded when the video changed meanwhile. Without it
/// (until v0.6) the result is placed for the first time.
#[allow(clippy::too_many_arguments)]
pub async fn handle_verify<Q: QueryClient, T: RemuxTools, E: SortEmitter>(
    envelope: &Envelope,
    verify: VerifyCompletedV1,
    queries: &Q,
    tools: &T,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    if verify.source_sha256.is_some() {
        return handle_reencode(envelope, &verify, emitter, storage, config, cache).await;
    }
    let source = PlaceSource::Verified(Box::new(verify));
    place_source(
        envelope, source, queries, tools, emitter, storage, config, cache,
    )
    .await
}

/// Puts the encoded file of a re-encode in place of the library file (7.6).
async fn handle_reencode<E: SortEmitter>(
    envelope: &Envelope,
    verify: &VerifyCompletedV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let video_id = verify.video_id.0.to_string();
    let env = LibraryEnv {
        storage: storage.clone(),
        config: Arc::new(SorterConfig::from(config)),
        artists: cache.snapshot(),
    };
    let emitter = CachingEmitter {
        inner: emitter,
        cache,
    };
    match apply_reencode(&envelope.id, verify, &env, &emitter).await {
        Ok(outcome) => {
            tracing::info!(%video_id, ?outcome, "re-encode finished");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(%video_id, error = %e, "re-encode failed temporarily; will retry");
            Err(HandlerError::Retry(format!("{video_id}: {e}")))
        }
    }
}

/// Auto-Leeren nach so vielen Tagen; `None` (Default) = aus.
fn auto_purge_days(cfg: &GeneratedConfig) -> Option<u64> {
    cfg.trash
        .as_ref()
        .and_then(|t| t.auto_purge_after_days)
        .map(std::num::NonZeroU64::get)
}

fn trash_failure(what: &str, e: TrashError) -> HandlerError {
    if e.is_permanent() {
        tracing::error!(error = %e, "{what} failed permanently");
        HandlerError::Permanent(format!("{what}: {e}"))
    } else {
        tracing::warn!(error = %e, "{what} failed temporarily; will retry");
        HandlerError::Retry(format!("{what}: {e}"))
    }
}

/// `vp.job.retry` with `stage: sort` (#212): puts a sort reject back into staging and sorts it
/// again against the current config and artist list. Other stages belong to other services.
#[allow(clippy::too_many_arguments)]
pub async fn handle_retry<Q: QueryClient, T: RemuxTools, E: SortEmitter>(
    envelope: &Envelope,
    cmd: JobRetryV1,
    queries: &Q,
    tools: &T,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    if cmd.stage != JobStage::Sort {
        return Ok(());
    }
    let video_id = cmd.video_id.0.to_string();
    match retry::prepare_retry(&envelope.id, &cmd.video_id, storage) {
        Ok(retry::RetryPrepared::Place(source)) => {
            place_source(
                envelope, *source, queries, tools, emitter, storage, config, cache,
            )
            .await
        }
        Ok(retry::RetryPrepared::Ignored(reason)) => {
            tracing::warn!(%video_id, ?reason, "sort retry ignored: nothing to retry");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(%video_id, error = %e, "sort retry failed temporarily; will retry");
            Err(HandlerError::Retry(format!("{video_id}: {e}")))
        }
    }
}

/// `vp.duplicate.resolve`: nur `discard` wirkt hier (Papierkorb); alles andere gehört dem Analyzer.
pub async fn handle_duplicate_resolve<E: SortEmitter>(
    envelope: &Envelope,
    cmd: DuplicateResolveV1,
    emitter: &E,
    storage: &StorageRoot,
) -> Result<(), HandlerError> {
    let outcome = trash::discard_duplicate(&envelope.id, &cmd, storage, emitter)
        .await
        .map_err(|e| trash_failure("duplicate.resolve", e))?;
    tracing::info!(video_id = %cmd.video_id.0.as_str(), ?outcome, "duplicate.resolve handled");
    Ok(())
}

/// `vp.reject.trash`: Reject in den Papierkorb.
pub async fn handle_reject_trash<E: SortEmitter>(
    envelope: &Envelope,
    cmd: RejectTrashV1,
    emitter: &E,
    storage: &StorageRoot,
) -> Result<(), HandlerError> {
    let outcome = trash::trash_reject(&envelope.id, &cmd, storage, emitter)
        .await
        .map_err(|e| trash_failure("reject.trash", e))?;
    tracing::info!(video_id = %cmd.video_id.0.as_str(), requested_by = %*cmd.requested_by, ?outcome, "reject.trash handled");
    Ok(())
}

/// `vp.trash.restore`.
pub async fn handle_trash_restore<E: SortEmitter>(
    envelope: &Envelope,
    cmd: TrashRestoreV1,
    emitter: &E,
    storage: &StorageRoot,
) -> Result<(), HandlerError> {
    let outcome = trash::restore(&envelope.id, &cmd, storage, emitter)
        .await
        .map_err(|e| trash_failure("trash.restore", e))?;
    tracing::info!(trash_id = %cmd.trash_id.as_str(), requested_by = %*cmd.requested_by, ?outcome, "trash restore handled");
    Ok(())
}

/// `vp.trash.purge`.
pub async fn handle_trash_purge<E: SortEmitter>(
    envelope: &Envelope,
    cmd: TrashPurgeV1,
    emitter: &E,
    storage: &StorageRoot,
) -> Result<(), HandlerError> {
    let report = trash::purge(&envelope.id, &cmd, storage, emitter)
        .await
        .map_err(|e| trash_failure("trash.purge", e))?;
    let requested = cmd.trash_ids.as_ref().map(Vec::len);
    tracing::info!(
        command_id = %envelope.id.as_str(),
        requested_by = %*cmd.requested_by,
        all = cmd.all.is_some(),
        requested,
        purged = report.purged.len(),
        reemitted = report.reemitted.len(),
        skipped = report.skipped.len(),
        already_purged = report.already_purged,
        "trash purge handled"
    );
    if requested.is_some_and(|n| n > 0) && report.confirmed() == 0 {
        tracing::warn!(
            command_id = %envelope.id.as_str(),
            skipped = ?report.skipped,
            "trash purge did nothing: no requested entry could be purged"
        );
    }
    Ok(())
}

/// Behandelt ein `vp.sort.assign` (manuelle Zuordnung aus `_Unsortiert`).
pub async fn handle_assign<E: SortEmitter>(
    envelope: &Envelope,
    cmd: SortAssignV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let video_id = cmd.video_id.0.to_string();
    let env = LibraryEnv {
        storage: storage.clone(),
        config: Arc::new(SorterConfig::from(config)),
        artists: cache.snapshot(),
    };
    let emitter = CachingEmitter {
        inner: emitter,
        cache,
    };
    match assign(&envelope.id, &cmd, &env, &emitter).await {
        Ok(outcome) => {
            tracing::info!(%video_id, ?outcome, "assign finished");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(%video_id, error = %e, "assign failed temporarily; will retry");
            Err(HandlerError::Retry(format!("{video_id}: {e}")))
        }
    }
}

/// Behandelt ein `vp.library.rename` (einsortiertes Video umbenennen). Ablehnungen sendet
/// `rename` selbst als `vp.sort.failed`; nur vorübergehende Fehler ergeben einen Retry.
pub async fn handle_library_rename<E: SortEmitter>(
    envelope: &Envelope,
    cmd: LibraryRenameV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let video_id = cmd.video_id.0.to_string();
    let env = LibraryEnv {
        storage: storage.clone(),
        config: Arc::new(SorterConfig::from(config)),
        artists: cache.snapshot(),
    };
    let emitter = CachingEmitter {
        inner: emitter,
        cache,
    };
    match rename(&envelope.id, &cmd, &env, &emitter).await {
        Ok(outcome) => {
            tracing::info!(%video_id, ?outcome, "rename finished");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(%video_id, error = %e, "rename failed temporarily; will retry");
            Err(HandlerError::Retry(format!("{video_id}: {e}")))
        }
    }
}

/// Behandelt ein `vp.artist.renamed`: Liste aktualisieren und alle Dateien des Künstlers an den
/// neuen Ordner verschieben (je Datei ein `vp.library.moved`). Aufrufer serialisiert (Mutex).
pub async fn handle_artist_renamed<E: SortEmitter>(
    envelope: &Envelope,
    ev: ArtistRenamedV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let (old, new) = (ev.old_name.to_string(), ev.new_name.to_string());
    cache.apply(&ArtistEvent::Renamed(ev));
    relocate_artists(
        envelope,
        &[old],
        &new,
        LibraryMovedV1Reason::ArtistRenamed,
        emitter,
        storage,
        config,
        cache,
    )
    .await
}

/// Behandelt ein `vp.artist.merged`: wie [`handle_artist_renamed`] für alle Quellen.
pub async fn handle_artist_merged<E: SortEmitter>(
    envelope: &Envelope,
    ev: ArtistMergedV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let sources: Vec<String> = ev.source_names.iter().map(|n| n.to_string()).collect();
    let target = ev.target_name.to_string();
    cache.apply(&ArtistEvent::Merged(ev));
    relocate_artists(
        envelope,
        &sources,
        &target,
        LibraryMovedV1Reason::ArtistMerged,
        emitter,
        storage,
        config,
        cache,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn relocate_artists<E: SortEmitter>(
    envelope: &Envelope,
    sources: &[String],
    target: &str,
    reason: LibraryMovedV1Reason,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let env = LibraryEnv {
        storage: storage.clone(),
        config: Arc::new(SorterConfig::from(config)),
        artists: cache.snapshot(),
    };
    match move_artist(&envelope.id, sources, target, reason, &env, emitter).await {
        Ok(n) => {
            tracing::info!(%reason, target, moved = n, "artist folders relocated");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(%reason, target, error = %e, "relocation failed temporarily; will retry");
            Err(HandlerError::Retry(format!("{target}: {e}")))
        }
    }
}

/// Behandelt ein `vp.artist.added`: Künstlerliste aktualisieren und Nachsortier-Vorschläge für
/// `_Unsortiert` melden (nichts wird verschoben). Doppelte Vorschläge sind unschädlich.
pub async fn handle_artist_added<E: SortEmitter>(
    envelope: &Envelope,
    added: ArtistAddedV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let name = added.name.to_string();
    cache.apply(&ArtistEvent::Added(added));
    let cfg = SorterConfig::from(config);
    if !cfg.suggest_on_new_artist {
        return Ok(());
    }
    let entries = unorganized(storage)
        .map_err(|e| HandlerError::Retry(format!("list unorganized videos: {e}")))?;
    for s in resort::suggestions(&entries, &cfg, &cache.snapshot(), &name) {
        let ev = SortEnvelope {
            id: Ulid::try_from(ulid::Ulid::generate().to_string().as_str())
                .expect("generated ulid is valid"),
            causation_id: envelope.id.clone(),
            video_id: Some(s.video_id.clone()),
            event: SortEvent::Suggested(s),
        };
        emitter
            .emit(&ev)
            .await
            .map_err(|e| HandlerError::Retry(e.to_string()))?;
    }
    Ok(())
}

/// `vp.artist.added` under the shared serial lock: either the video is placed completely before
/// the suggestion scan, or the cache already knows the artist when the video is sorted.
pub async fn on_artist_added<E: SortEmitter>(
    serial: &SerialLock,
    envelope: &Envelope,
    added: ArtistAddedV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let _guard = serial.lock().await;
    handle_artist_added(envelope, added, emitter, storage, config, cache).await
}

/// Event ID derived from the command ID, so a redelivered command republishes under the same ID
/// (JetStream drops the duplicate). `n` must differ per event of one command.
fn derived_id(command: &Ulid, n: u128) -> Result<Ulid, HandlerError> {
    let base = ulid::Ulid::from_string(command.as_str())
        .map_err(|e| HandlerError::Permanent(format!("invalid command id {}: {e}", **command)))?;
    let id = ulid::Ulid::from(u128::from(base) ^ n);
    Ulid::try_from(id.to_string().as_str())
        .map_err(|e| HandlerError::Permanent(format!("derived id invalid: {e}")))
}

/// Behandelt ein `vp.artist.prerun`: Namen der Inbox lesen (nichts wird verschoben) und das
/// Ergebnis als `vp.artist.prerun_completed` melden, `causation_id` = Command-ID. Bei erneuter
/// Zustellung wird neu gerechnet und mit derselben Event-ID gesendet.
pub async fn handle_artist_prerun<E: SortEmitter>(
    envelope: &Envelope,
    cmd: ArtistPrerunV1,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let rel = cmd.path.as_ref().map_or("inbox", |p| p.as_str());
    let dir = match storage.resolve_existing(rel) {
        Ok(dir) => dir,
        Err(vp_common::paths::PathError::Io(e)) => {
            tracing::warn!(path = rel, error = %e, "prerun folder not readable; will retry");
            return Err(HandlerError::Retry(format!("{rel}: {e}")));
        }
        Err(e) => {
            tracing::error!(path = rel, error = %e, "prerun path rejected");
            return Err(HandlerError::Permanent(format!("{rel}: {e}")));
        }
    };
    let (cfg, known) = (SorterConfig::from(config), cache.artists());
    let report = tokio::task::spawn_blocking(move || {
        let files: Vec<ScannedFile> = prerun::scan(&dir)?;
        Ok::<_, std::io::Error>(prerun::analyze_prerun(&files, &cfg, &known))
    })
    .await
    .map_err(|e| HandlerError::Retry(format!("prerun task: {e}")))?
    .map_err(|e| HandlerError::Retry(format!("scan {rel}: {e}")))?;
    if report.dropped_candidates > 0 {
        tracing::warn!(
            dropped = report.dropped_candidates,
            "too many prerun candidates; least frequent ones left out"
        );
    }
    tracing::info!(
        files = report.files_scanned,
        candidates = report.candidates.len(),
        forecast = report.unorganized_forecast,
        "prerun finished"
    );
    let ev = SortEnvelope {
        id: derived_id(&envelope.id, 1)?,
        causation_id: envelope.id.clone(),
        video_id: None,
        event: SortEvent::PrerunCompleted(report.to_event()),
    };
    emitter
        .emit(&ev)
        .await
        .map_err(|e| HandlerError::Retry(e.to_string()))
}

/// Behandelt ein `vp.artist.import`: je neuem Künstler ein `vp.artist.added` mit `source: import`.
/// Bekannte Künstler werden übersprungen: Aliasse zu Bestandskünstlern veröffentlicht der Catalog
/// selbst (`alias_added`), der Sorter darf das nicht.
pub async fn handle_artist_import<E: SortEmitter>(
    envelope: &Envelope,
    cmd: ArtistImportV1,
    emitter: &E,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let matching = SorterConfig::from(config).matching;
    let emitter = CachingEmitter {
        inner: emitter,
        cache,
    };
    let (mut added, mut skipped) = (0usize, 0usize);
    for (i, item) in cmd.artists.iter().enumerate() {
        let name = vp_common::paths::nfc(item.name.trim());
        let key = fold(&name, matching);
        let (Ok(name), Ok(match_key)) = (
            vp_common::generated::ArtistName::try_from(name.as_str()),
            vp_common::generated::MatchKey::try_from(key.as_str()),
        ) else {
            tracing::warn!(name = %*item.name, "import entry has an invalid name; skipped");
            skipped += 1;
            continue;
        };
        if cache.snapshot().resolve(&name).is_some() {
            if item.aliases.as_ref().is_some_and(|a| !a.is_empty()) {
                tracing::warn!(name = %*name, "artist already known; its aliases are not added by the sorter");
            }
            skipped += 1;
            continue;
        }
        let ev = SortEnvelope {
            id: derived_id(&envelope.id, i as u128 + 1)?,
            causation_id: envelope.id.clone(),
            video_id: None,
            event: SortEvent::ArtistAdded(ArtistAddedV1 {
                aliases: item.aliases.clone().filter(|a| !a.is_empty()),
                match_key,
                name,
                source: ArtistSource::Import,
            }),
        };
        emitter
            .emit(&ev)
            .await
            .map_err(|e| HandlerError::Retry(e.to_string()))?;
        added += 1;
    }
    tracing::info!(added, skipped, requested_by = %*cmd.requested_by, "artist import handled");
    Ok(())
}

/// Spawns a listener for one artist subject that only updates the cache (no files are moved).
macro_rules! spawn_cache_listener {
    ($sub:expr, $payload:ty, $wrap:expr, $cache:expr, $shutdown:expr, $gate:expr) => {{
        let (sub, cache, shutdown, gate) = ($sub, $cache, $shutdown, $gate);
        tokio::spawn(async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<$payload>| {
                let cache = &cache;
                async move {
                    cache.apply(&$wrap(incoming.payload));
                    Ok(())
                }
            };
            sub.run(&store, handler, shutdown, Some(gate)).await;
        })
    }};
}

/// Lädt die Künstlerliste mit Backoff, bis es gelingt oder der Dienst endet.
async fn load_artists<Q: QueryClient>(
    cache: &ArtistCache,
    queries: &Q,
    cfg: &GeneratedConfig,
    health: &HealthHandle,
    shutdown: &CancellationToken,
) -> bool {
    let matching = SorterConfig::from(cfg).matching;
    let mut wait = LOAD_BACKOFF_START;
    loop {
        match cache.load(queries, matching).await {
            Ok(()) => {
                health.set_degraded(None);
                return true;
            }
            Err(e) => {
                tracing::warn!(error = %e, ?wait, "artist list not loaded; retrying");
                health.set_degraded(Some(format!("Künstlerliste nicht geladen: {e}")));
            }
        }
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = shutdown.cancelled() => return false,
        }
        wait = (wait * 2).min(LOAD_BACKOFF_MAX);
    }
}

/// Startet Künstlerliste und Consumer und läuft bis zum Shutdown.
pub async fn run(runtime: Runtime, tools: FfmpegTools) -> anyhow::Result<()> {
    let storage = runtime.require_storage_root()?.clone();
    let cfg_watch = runtime.config_watch::<GeneratedConfig>().await?;
    let queries = NatsQueryClient::new(runtime.client.clone(), DEFAULT_QUERY_TIMEOUT);
    let cache = Arc::new(ArtistCache::default());
    let shutdown = runtime.shutdown.clone();

    // Artist events are Core subscriptions (every instance sees them, no per-instance consumers).
    // Subscribe before loading so changes during the load are buffered and applied afterwards.
    let added_sub =
        subscribe_broadcast::<ArtistAddedV1>(&runtime.client, ArtistAddedV1::SUBJECT).await?;
    let renamed_sub =
        subscribe_broadcast::<ArtistRenamedV1>(&runtime.client, ArtistRenamedV1::SUBJECT).await?;
    let merged_sub =
        subscribe_broadcast::<ArtistMergedV1>(&runtime.client, ArtistMergedV1::SUBJECT).await?;
    let removed_sub =
        subscribe_broadcast::<ArtistRemovedV1>(&runtime.client, ArtistRemovedV1::SUBJECT).await?;
    let alias_added_sub =
        subscribe_broadcast::<ArtistAliasAddedV1>(&runtime.client, ArtistAliasAddedV1::SUBJECT)
            .await?;
    let alias_removed_sub =
        subscribe_broadcast::<ArtistAliasRemovedV1>(&runtime.client, ArtistAliasRemovedV1::SUBJECT)
            .await?;
    let verify_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", VerifyCompletedV1::SUBJECT),
    )
    .await?;

    let sort_request_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", SortRequestedV1::SUBJECT),
    )
    .await?;

    let assign_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", SortAssignV1::SUBJECT),
    )
    .await?;

    let rename_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", LibraryRenameV1::SUBJECT),
    )
    .await?;

    let resolve_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", DuplicateResolveV1::SUBJECT),
    )
    .await?;
    let reject_trash_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", RejectTrashV1::SUBJECT),
    )
    .await?;
    let restore_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", TrashRestoreV1::SUBJECT),
    )
    .await?;
    let purge_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", TrashPurgeV1::SUBJECT),
    )
    .await?;
    let prerun_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", ArtistPrerunV1::SUBJECT),
    )
    .await?;
    let import_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", ArtistImportV1::SUBJECT),
    )
    .await?;

    // Ohne Künstlerliste würden Videos fälschlich in `_Unsortiert` landen: nichts annehmen.
    let initial = cfg_watch.current().value;
    if !load_artists(&cache, &queries, &initial, &runtime.health(), &shutdown).await {
        // Shutdown vor dem ersten erfolgreichen Laden: sauber beenden (letzter Heartbeat).
        runtime.run_until_shutdown().await?;
        return Ok(());
    }
    let serial: SerialLock = SerialLock::default();
    let added = {
        let (cache, storage, serial) = (cache.clone(), storage.clone(), serial.clone());
        let (emitter, shutdown) = (NatsSortEmitter(runtime.publisher.clone()), shutdown.clone());
        let (cfg_rx, gate) = (cfg_watch.subscribe(), runtime.pause_gate());
        async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<ArtistAddedV1>| {
                let cfg = cfg_rx.borrow().value.clone();
                let (cache, storage, emitter, serial) = (&cache, &storage, &emitter, &serial);
                async move {
                    on_artist_added(
                        serial,
                        &incoming.envelope,
                        incoming.payload,
                        emitter,
                        storage,
                        &cfg,
                        cache,
                    )
                    .await
                }
            };
            added_sub.run(&store, handler, shutdown, Some(gate)).await;
        }
    };
    tokio::spawn(added);
    let renamed = {
        let (cache, storage, serial) = (cache.clone(), storage.clone(), serial.clone());
        let (emitter, shutdown) = (NatsSortEmitter(runtime.publisher.clone()), shutdown.clone());
        let (cfg_rx, gate) = (cfg_watch.subscribe(), runtime.pause_gate());
        async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<ArtistRenamedV1>| {
                let cfg = cfg_rx.borrow().value.clone();
                let (cache, storage, emitter, serial) = (&cache, &storage, &emitter, &serial);
                async move {
                    let _guard = serial.lock().await;
                    handle_artist_renamed(
                        &incoming.envelope,
                        incoming.payload,
                        emitter,
                        storage,
                        &cfg,
                        cache,
                    )
                    .await
                }
            };
            renamed_sub.run(&store, handler, shutdown, Some(gate)).await;
        }
    };
    let merged = {
        let (cache, storage, serial) = (cache.clone(), storage.clone(), serial.clone());
        let (emitter, shutdown) = (NatsSortEmitter(runtime.publisher.clone()), shutdown.clone());
        let (cfg_rx, gate) = (cfg_watch.subscribe(), runtime.pause_gate());
        async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<ArtistMergedV1>| {
                let cfg = cfg_rx.borrow().value.clone();
                let (cache, storage, emitter, serial) = (&cache, &storage, &emitter, &serial);
                async move {
                    let _guard = serial.lock().await;
                    handle_artist_merged(
                        &incoming.envelope,
                        incoming.payload,
                        emitter,
                        storage,
                        &cfg,
                        cache,
                    )
                    .await
                }
            };
            merged_sub.run(&store, handler, shutdown, Some(gate)).await;
        }
    };
    tokio::spawn(renamed);
    tokio::spawn(merged);
    // Removal and alias changes only update the list; no files are moved.
    spawn_cache_listener!(
        removed_sub,
        ArtistRemovedV1,
        ArtistEvent::Removed,
        cache.clone(),
        shutdown.clone(),
        runtime.pause_gate()
    );
    spawn_cache_listener!(
        alias_added_sub,
        ArtistAliasAddedV1,
        ArtistEvent::AliasAdded,
        cache.clone(),
        shutdown.clone(),
        runtime.pause_gate()
    );
    spawn_cache_listener!(
        alias_removed_sub,
        ArtistAliasRemovedV1,
        ArtistEvent::AliasRemoved,
        cache.clone(),
        shutdown.clone(),
        runtime.pause_gate()
    );

    // Artist events are Core subscriptions (at most once): anything published while the
    // connection was down is lost, so reload the list after every reconnect.
    {
        let client = runtime.client.clone();
        let queries = NatsQueryClient::new(client.clone(), DEFAULT_QUERY_TIMEOUT);
        let (cache, health, shutdown) = (cache.clone(), runtime.health(), shutdown.clone());
        let cfg_rx = cfg_watch.subscribe();
        tokio::spawn(async move {
            let mut was_connected = true;
            let mut tick = tokio::time::interval(RECONNECT_POLL);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    () = shutdown.cancelled() => break,
                }
                let now = is_connected(&client);
                if now && !was_connected {
                    tracing::info!("NATS reconnected; reloading artist list");
                    let cfg = cfg_rx.borrow().value.clone();
                    if !load_artists(&cache, &queries, &cfg, &health, &shutdown).await {
                        break;
                    }
                }
                was_connected = now;
            }
        });
    }

    // Geänderte Vergleichsregeln gelten sofort für neue Ablagen.
    let mut cfg_rx = cfg_watch.subscribe();
    let (rx_cache, rx_shutdown) = (cache.clone(), shutdown.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = cfg_rx.changed() => {
                    if changed.is_err() { break; }
                    let value = cfg_rx.borrow_and_update().value.clone();
                    rx_cache.set_match_config(SorterConfig::from(&*value).matching);
                }
                () = rx_shutdown.cancelled() => break,
            }
        }
    });

    // `vp.job.retry` (stage sort) is a Core broadcast like at the analyzer and encoder.
    let retry_sub = subscribe_broadcast::<JobRetryV1>(&runtime.client, "vp.job.retry").await?;
    {
        let (cache, storage, serial) = (cache.clone(), storage.clone(), serial.clone());
        let tools = tools.clone();
        let emitter = NatsSortEmitter(runtime.publisher.clone());
        let queries = NatsQueryClient::new(runtime.client.clone(), DEFAULT_QUERY_TIMEOUT);
        let (cfg_rx, gate, shutdown) = (
            cfg_watch.subscribe(),
            runtime.pause_gate(),
            shutdown.clone(),
        );
        tokio::spawn(async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<JobRetryV1>| {
                let cfg = cfg_rx.borrow().value.clone();
                let (cache, storage, emitter, queries, serial, tools) =
                    (&cache, &storage, &emitter, &queries, &serial, &tools);
                async move {
                    if incoming.payload.stage != JobStage::Sort {
                        return Ok(());
                    }
                    let _guard = serial.lock().await;
                    handle_retry(
                        &incoming.envelope,
                        incoming.payload,
                        queries,
                        tools,
                        emitter,
                        storage,
                        &cfg,
                        cache,
                    )
                    .await
                }
            };
            retry_sub.run(&store, handler, shutdown, Some(gate)).await;
        });
    }

    let emitter = NatsSortEmitter(runtime.publisher.clone());
    let store = MemoryProcessedStore::default();
    let handler = |incoming: Incoming<VerifyCompletedV1>, _d| {
        let (cfg, cache) = (cfg_watch.current().value, cache.clone());
        let (queries, emitter, storage, serial) = (&queries, &emitter, &storage, &serial);
        let tools = &tools;
        async move {
            let _guard = serial.lock().await;
            handle_verify(
                &incoming.envelope,
                incoming.payload,
                queries,
                tools,
                emitter,
                storage,
                &cfg,
                &cache,
            )
            .await
        }
    };
    let gate = runtime.pause_gate();
    let sd = shutdown.clone();
    let consume = run_consumer_gated(verify_consumer, &store, handler, sd, 1, gate);
    let sort_request_store = MemoryProcessedStore::default();
    let sort_request_handler = |incoming: Incoming<SortRequestedV1>, _d| {
        let (cfg, cache) = (cfg_watch.current().value, cache.clone());
        let (queries, emitter, storage, serial) = (&queries, &emitter, &storage, &serial);
        let tools = &tools;
        async move {
            let _guard = serial.lock().await;
            handle_sort_request(
                &incoming.envelope,
                incoming.payload,
                queries,
                tools,
                emitter,
                storage,
                &cfg,
                &cache,
            )
            .await
        }
    };
    let consume_sort_request = run_consumer_gated(
        sort_request_consumer,
        &sort_request_store,
        sort_request_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );
    let assign_store = MemoryProcessedStore::default();
    let assign_handler = |incoming: Incoming<SortAssignV1>, _d| {
        let (cfg, cache) = (cfg_watch.current().value, cache.clone());
        let (emitter, storage, serial) = (&emitter, &storage, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_assign(
                &incoming.envelope,
                incoming.payload,
                emitter,
                storage,
                &cfg,
                &cache,
            )
            .await
        }
    };
    let consume_assign = run_consumer_gated(
        assign_consumer,
        &assign_store,
        assign_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );

    let rename_store = MemoryProcessedStore::default();
    let rename_handler = |incoming: Incoming<LibraryRenameV1>, _d| {
        let (cfg, cache) = (cfg_watch.current().value, cache.clone());
        let (emitter, storage, serial) = (&emitter, &storage, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_library_rename(
                &incoming.envelope,
                incoming.payload,
                emitter,
                storage,
                &cfg,
                &cache,
            )
            .await
        }
    };
    let consume_rename = run_consumer_gated(
        rename_consumer,
        &rename_store,
        rename_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );

    let resolve_store = MemoryProcessedStore::default();
    let resolve_handler = |incoming: Incoming<DuplicateResolveV1>, _d| {
        let (emitter, storage, serial) = (&emitter, &storage, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_duplicate_resolve(&incoming.envelope, incoming.payload, emitter, storage).await
        }
    };
    let consume_resolve = run_consumer_gated(
        resolve_consumer,
        &resolve_store,
        resolve_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );
    let reject_trash_store = MemoryProcessedStore::default();
    let reject_trash_handler = |incoming: Incoming<RejectTrashV1>, _d| {
        let (emitter, storage, serial) = (&emitter, &storage, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_reject_trash(&incoming.envelope, incoming.payload, emitter, storage).await
        }
    };
    let consume_reject_trash = run_consumer_gated(
        reject_trash_consumer,
        &reject_trash_store,
        reject_trash_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );
    let restore_store = MemoryProcessedStore::default();
    let restore_handler = |incoming: Incoming<TrashRestoreV1>, _d| {
        let (emitter, storage, serial) = (&emitter, &storage, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_trash_restore(&incoming.envelope, incoming.payload, emitter, storage).await
        }
    };
    let consume_restore = run_consumer_gated(
        restore_consumer,
        &restore_store,
        restore_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );
    let purge_store = MemoryProcessedStore::default();
    let purge_handler = |incoming: Incoming<TrashPurgeV1>, _d| {
        let (emitter, storage, serial) = (&emitter, &storage, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_trash_purge(&incoming.envelope, incoming.payload, emitter, storage).await
        }
    };
    let consume_purge = run_consumer_gated(
        purge_consumer,
        &purge_store,
        purge_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );
    // Prerun only reads names, so it does not take the serial lock (a long scan must not block
    // placements). Import changes the artist list and is serialized with them.
    let prerun_store = MemoryProcessedStore::default();
    let prerun_handler = |incoming: Incoming<ArtistPrerunV1>, _d| {
        let (cfg, cache) = (cfg_watch.current().value, cache.clone());
        let (emitter, storage) = (&emitter, &storage);
        async move {
            handle_artist_prerun(
                &incoming.envelope,
                incoming.payload,
                emitter,
                storage,
                &cfg,
                &cache,
            )
            .await
        }
    };
    let consume_prerun = run_consumer_gated(
        prerun_consumer,
        &prerun_store,
        prerun_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );
    let import_store = MemoryProcessedStore::default();
    let import_handler = |incoming: Incoming<ArtistImportV1>, _d| {
        let (cfg, cache) = (cfg_watch.current().value, cache.clone());
        let (emitter, serial) = (&emitter, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_artist_import(&incoming.envelope, incoming.payload, emitter, &cfg, &cache).await
        }
    };
    let consume_import = run_consumer_gated(
        import_consumer,
        &import_store,
        import_handler,
        shutdown.clone(),
        1,
        runtime.pause_gate(),
    );
    let auto_purge = async {
        let mut tick = tokio::time::interval(AUTO_PURGE_INTERVAL);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                () = shutdown.cancelled() => return,
            }
            let Some(days) = auto_purge_days(&cfg_watch.current().value) else {
                continue;
            };
            let _guard = serial.lock().await;
            match trash::auto_purge(&storage, &emitter, days, trash::now_secs()).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(purged = n, days, "trash auto-purge"),
                Err(e) => tracing::warn!(error = %e, "trash auto-purge failed; will retry"),
            }
        }
    };
    match trash::migrate_legacy(&storage) {
        Ok(0) => {}
        Ok(n) => tracing::info!(entries = n, "trash index migrated from sort markers"),
        Err(e) => tracing::warn!(error = %e, "trash index migration failed"),
    }

    let on_consumer_end = {
        let health = runtime.health();
        move |reason: String| health.set_degraded(Some(reason))
    };
    let ((), (), (), (), (), (), (), (), (), (), (), shut) = tokio::join!(
        watch_consumer("verify.completed", consume, &on_consumer_end),
        watch_consumer("sort.requested", consume_sort_request, &on_consumer_end),
        watch_consumer("sort.assign", consume_assign, &on_consumer_end),
        watch_consumer("library.rename", consume_rename, &on_consumer_end),
        watch_consumer("duplicate.resolve", consume_resolve, &on_consumer_end),
        watch_consumer("reject.trash", consume_reject_trash, &on_consumer_end),
        watch_consumer("trash.restore", consume_restore, &on_consumer_end),
        watch_consumer("trash.purge", consume_purge, &on_consumer_end),
        watch_consumer("artist.prerun", consume_prerun, &on_consumer_end),
        watch_consumer("artist.import", consume_import, &on_consumer_end),
        auto_purge,
        runtime.run_until_shutdown()
    );
    shut?;
    Ok(())
}

/// Awaits a consumer future and, as soon as it ends with an error (e.g. the message stream could
/// not be re-opened), logs it at error level and reports it via `on_end` (sets `degraded`).
/// Without this a dead consumer would only show up in the log at shutdown while its commands
/// pile up unprocessed in the stream.
pub(crate) async fn watch_consumer<F>(name: &str, fut: F, on_end: &impl Fn(String))
where
    F: std::future::Future<Output = Result<(), vp_common::nats::NatsError>>,
{
    if let Err(e) = fut.await {
        tracing::error!(consumer = name, error = %e, "consumer ended");
        on_end(format!("Consumer {name} beendet: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::MemoryEmitter;
    use crate::remux::testing::NoRemux;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;
    use vp_common::generated::CatalogVideoGetResponseV1;
    use vp_common::nats::{EventContext, MockQueryClient, QueryError, Source, build_envelope};

    #[tokio::test]
    async fn consumer_end_marks_degraded() {
        use std::sync::Mutex;
        let seen = Mutex::new(Vec::new());
        let report = |reason: String| seen.lock().unwrap().push(reason);
        watch_consumer("trash.purge", async { Ok(()) }, &report).await;
        assert!(seen.lock().unwrap().is_empty());
        let failing = async {
            Err(vp_common::nats::NatsError::JetStream(
                "stream closed".into(),
            ))
        };
        watch_consumer("trash.purge", failing, &report).await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("trash.purge") && seen[0].contains("stream closed"));
    }

    const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    const OLD: &str = "01J9QH2B4C6D8E0F1G3H5J7K9M";

    struct Fx {
        _dir: tempfile::TempDir,
        root: PathBuf,
        storage: StorageRoot,
        cache: ArtistCache,
        cfg: GeneratedConfig,
    }

    fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        let fx = Fx {
            root: storage.root().to_path_buf(),
            _dir: dir,
            storage,
            cache: ArtistCache::default(),
            cfg: GeneratedConfig::default(),
        };
        fx.cache.apply(&ArtistEvent::Added(
            serde_json::from_value(json!({
                "name": "Lena Muster", "match_key": "lena muster", "source": "import"
            }))
            .unwrap(),
        ));
        fx.put(&format!("staging/{VID}/out.mp4"), "encoded");
        fx.put(&format!("work/{VID}/original.mkv"), "original");
        fx
    }

    impl Fx {
        fn put(&self, logical: &str, content: &str) {
            let p = self.root.join(logical);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }

        fn exists(&self, logical: &str) -> bool {
            self.root.join(logical).exists()
        }

        async fn handle<Q: QueryClient>(
            &self,
            ev: &(Envelope, VerifyCompletedV1),
            q: &Q,
            em: &MemoryEmitter,
        ) -> Result<(), HandlerError> {
            handle_verify(
                &ev.0,
                ev.1.clone(),
                q,
                &NoRemux,
                em,
                &self.storage,
                &self.cfg,
                &self.cache,
            )
            .await
        }
    }

    fn verify_event(name: &str, replaces: bool) -> (Envelope, VerifyCompletedV1) {
        let example: Value = serde_json::from_str(include_str!(
            "../../../schemas/examples/verify.completed.v1.json"
        ))
        .unwrap();
        let mut data = example["data"].clone();
        data["original_name"] = name.into();
        data["path"] = format!("staging/{VID}/out.mp4").into();
        data.as_object_mut().unwrap().remove("inbox_relpath");
        if !replaces {
            data.as_object_mut().unwrap().remove("replaces_video_id");
        }
        let verify: VerifyCompletedV1 = serde_json::from_value(data).unwrap();
        let env = build_envelope(
            &verify,
            &Source::new("encoder", "test").unwrap(),
            &EventContext::for_video(&verify.video_id),
        )
        .unwrap();
        (env, verify)
    }

    fn old_video(stored_path: Option<&str>) -> MockQueryClient {
        let mut v = json!({
            "video_id": OLD, "status": "stored", "original_name": "old.mkv",
            "origin": "manual", "sha256_original": "a".repeat(64),
            "source": { "audio_codecs": [] }
        });
        if let Some(p) = stored_path {
            v["stored_path"] = p.into();
        }
        let resp: CatalogVideoGetResponseV1 = serde_json::from_value(v).unwrap();
        MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(resp)
    }

    fn types(em: &MemoryEmitter) -> Vec<&'static str> {
        em.sent().iter().map(|e| e.event.event_type()).collect()
    }

    fn retry_event(stage: &str) -> (Envelope, JobRetryV1) {
        let cmd: JobRetryV1 = serde_json::from_value(json!({
            "video_id": VID, "stage": stage, "requested_by": "admin"
        }))
        .unwrap();
        let env = build_envelope(
            &cmd,
            &Source::new("catalog", "test").unwrap(),
            &EventContext::for_video(&cmd.video_id),
        )
        .unwrap();
        (env, cmd)
    }

    #[tokio::test]
    async fn sort_retry_sorts_a_sort_reject_and_other_stages_are_ignored() {
        let mut fx = fixture();
        fx.cfg = serde_json::from_value(json!({ "unorganized_fallback": false })).unwrap();
        let (em, q) = (MemoryEmitter::new(), MockQueryClient::new());
        let ev = verify_event("irgendein video.mkv", false);
        fx.handle(&ev, &q, &em).await.unwrap();
        assert!(fx.exists(&format!("rejected/{VID}/out.mp4")));
        assert_eq!(types(&em), ["video.rejected"]);

        let run = |(env, cmd): (Envelope, JobRetryV1), cfg: GeneratedConfig| {
            let (q, em, fx) = (&q, &em, &fx);
            async move { handle_retry(&env, cmd, q, &NoRemux, em, &fx.storage, &cfg, &fx.cache).await }
        };
        // Another stage: nothing happens.
        run(retry_event("encode"), fx.cfg.clone()).await.unwrap();
        assert!(fx.exists(&format!("rejected/{VID}/out.mp4")));
        // Sort stage with the fallback enabled again: the video moves on.
        let retry = retry_event("sort");
        run(retry.clone(), GeneratedConfig::default())
            .await
            .unwrap();
        assert!(fx.exists("library/_Unsortiert/irgendein video.mp4"));
        assert!(!fx.exists(&format!("rejected/{VID}/out.mp4")));
        assert_eq!(
            types(&em),
            ["video.rejected", "sort.unorganized", "trash.added"]
        );
        // Redelivery sends nothing new.
        let sent = em.sent();
        run(retry, GeneratedConfig::default()).await.unwrap();
        assert_eq!(em.sent(), sent);
    }

    #[test]
    fn auto_purge_is_off_by_default() {
        assert_eq!(auto_purge_days(&GeneratedConfig::default()), None);
        let cfg: GeneratedConfig =
            serde_json::from_value(json!({ "trash": { "auto_purge_after_days": 3 } })).unwrap();
        assert_eq!(auto_purge_days(&cfg), Some(3));
    }

    #[tokio::test]
    async fn places_file_and_trashes_original() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        let ev = verify_event("Lena Muster - Lied.mkv", false);
        fx.handle(&ev, &q, &em).await.unwrap();
        assert!(fx.exists("library/jkl/Lena Muster/Lied.mp4"));
        assert!(fx.exists(&format!("trash/{VID}/original/original.mkv")));
        assert_eq!(types(&em), ["sort.completed", "trash.added"]);
        assert_eq!(q.calls("vp.catalog.video.get"), 0);
    }

    #[tokio::test]
    async fn replaced_video_is_looked_up_and_trashed() {
        let fx = fixture();
        fx.put("library/jkl/Lena Muster/Lied.mp4", "old version");
        let em = MemoryEmitter::new();
        let q = old_video(Some("library/jkl/Lena Muster/Lied.mp4"));
        fx.handle(&verify_event("Lena Muster - Lied.mkv", true), &q, &em)
            .await
            .unwrap();
        assert_eq!(q.calls("vp.catalog.video.get"), 1);
        assert!(fx.exists(&format!("trash/{OLD}/replaced/Lied.mp4")));
        assert!(!fx.exists("library/jkl/Lena Muster/Lied.mp4"));
        assert_eq!(types(&em), ["sort.completed", "trash.added", "trash.added"]);
    }

    #[tokio::test]
    async fn unknown_or_pathless_replaced_video_places_without_replacing() {
        for q in [
            old_video(None),
            MockQueryClient::new().with_error(
                "vp.catalog.video.get",
                QueryError::Service {
                    subject: "vp.catalog.video.get".into(),
                    code: 404,
                    message: "not found".into(),
                },
            ),
        ] {
            let fx = fixture();
            let em = MemoryEmitter::new();
            fx.handle(&verify_event("Lena Muster - Lied.mkv", true), &q, &em)
                .await
                .unwrap();
            assert!(fx.exists("library/jkl/Lena Muster/Lied.mp4"));
            assert_eq!(types(&em), ["sort.completed", "trash.added"]);
        }
    }

    fn request_event(name: &str, replaces: bool) -> (Envelope, SortRequestedV1) {
        let example: Value = serde_json::from_str(include_str!(
            "../../../schemas/examples/sort.requested.v1.json"
        ))
        .unwrap();
        let mut data = example["data"].clone();
        data["original_name"] = name.into();
        data.as_object_mut().unwrap().remove("inbox_relpath");
        if !replaces {
            data.as_object_mut().unwrap().remove("replaces_video_id");
        }
        let request: SortRequestedV1 = serde_json::from_value(data).unwrap();
        let env = build_envelope(
            &request,
            &Source::new("analyzer", "test").unwrap(),
            &EventContext::for_video(&request.video_id),
        )
        .unwrap();
        (env, request)
    }

    async fn handle_request<Q: QueryClient>(
        fx: &Fx,
        ev: &(Envelope, SortRequestedV1),
        q: &Q,
        em: &MemoryEmitter,
    ) -> Result<(), HandlerError> {
        handle_sort_request(
            &ev.0,
            ev.1.clone(),
            q,
            &NoRemux,
            em,
            &fx.storage,
            &fx.cfg,
            &fx.cache,
        )
        .await
    }

    #[tokio::test]
    async fn sort_request_places_from_work_without_replaced_video() {
        let fx = fixture();
        let (em, q) = (MemoryEmitter::new(), MockQueryClient::new());
        handle_request(
            &fx,
            &request_event("Lena Muster - Lied.mkv", false),
            &q,
            &em,
        )
        .await
        .unwrap();
        assert!(fx.exists("library/jkl/Lena Muster/Lied.mkv"));
        assert!(!fx.exists(&format!("work/{VID}/original.mkv")));
        assert_eq!(types(&em), ["sort.completed"]);
    }

    #[tokio::test]
    async fn sort_request_with_unavailable_ffmpeg_retries_and_moves_nothing() {
        use crate::remux::testing::{MockRemuxTools, Mode};
        let fx = fixture();
        let (em, q) = (MemoryEmitter::new(), MockQueryClient::new());
        let ev = request_event("Lena Muster - Lied.mkv", false);
        let mut request = ev.1.clone();
        request.source_probe.audio_streams =
            serde_json::from_value(json!([{ "codec": "aac" }])).unwrap();
        request.source_probe.subtitle_streams = vec![];
        let tools = MockRemuxTools::for_source(&request.source_probe);
        tools.set_remux(Mode::Unavailable);
        let mut cfg = fx.cfg.clone();
        cfg.remux_to_mp4 = true;
        let run = || {
            handle_sort_request(
                &ev.0,
                request.clone(),
                &q,
                &tools,
                &em,
                &fx.storage,
                &cfg,
                &fx.cache,
            )
        };
        let err = run().await.unwrap_err();
        assert!(matches!(err, HandlerError::Retry(_)), "{err:?}");
        assert!(fx.exists(&format!("work/{VID}/original.mkv")));
        assert!(em.sent().is_empty());
        // Redelivery with working tools places the remuxed file.
        tools.set_remux(Mode::Ok);
        run().await.unwrap();
        assert!(fx.exists("library/jkl/Lena Muster/Lied.mp4"));
        assert_eq!(types(&em), ["sort.completed", "trash.added"]);
    }

    #[tokio::test]
    async fn sort_request_looks_up_and_trashes_replaced_video() {
        let fx = fixture();
        fx.put("library/x/Alt/Alt.mp4", "old");
        let (em, q) = (
            MemoryEmitter::new(),
            old_video(Some("library/x/Alt/Alt.mp4")),
        );
        handle_request(&fx, &request_event("Lena Muster - Lied.mkv", true), &q, &em)
            .await
            .unwrap();
        assert_eq!(types(&em), ["sort.completed", "trash.added"]);
        assert!(fx.exists(&format!("trash/{OLD}/replaced/Alt.mp4")));
    }

    #[tokio::test]
    async fn sort_request_catalog_timeout_retries_and_moves_nothing() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new().with_error(
            "vp.catalog.video.get",
            QueryError::Timeout {
                subject: "vp.catalog.video.get".into(),
            },
        );
        let err = handle_request(&fx, &request_event("Lena Muster - Lied.mkv", true), &q, &em)
            .await
            .unwrap_err();
        assert!(matches!(err, HandlerError::Retry(_)), "{err:?}");
        assert!(fx.exists(&format!("work/{VID}/original.mkv")));
        assert!(!fx.exists("library/jkl/Lena Muster/Lied.mkv"));
        assert!(em.sent().is_empty());
    }

    #[tokio::test]
    async fn sort_request_conflicting_event_is_permanent() {
        let fx = fixture();
        let (em, q) = (MemoryEmitter::new(), MockQueryClient::new());
        handle_request(
            &fx,
            &request_event("Lena Muster - Lied.mkv", false),
            &q,
            &em,
        )
        .await
        .unwrap();
        let err = handle_request(
            &fx,
            &request_event("Lena Muster - Lied.mkv", false),
            &q,
            &em,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, HandlerError::Permanent(_)), "{err:?}");
    }

    #[tokio::test]
    async fn verify_with_source_sha256_applies_the_encoded_file() {
        let fx = fixture();
        let (em, q) = (MemoryEmitter::new(), MockQueryClient::new());
        // First placement without `source_sha256` (v0.6 flow), then a re-encode of that file.
        fx.handle(&verify_event("Lena Muster - Lied.mkv", false), &q, &em)
            .await
            .unwrap();
        let placed = "library/jkl/Lena Muster/Lied.mp4";
        assert_eq!(fs::read_to_string(fx.root.join(placed)).unwrap(), "encoded");
        let marker = crate::library::SortMarker::load(&fx.root.join(format!("staging/{VID}")))
            .unwrap()
            .unwrap();
        fx.put(&format!("staging/{VID}/out.mp4"), "second");
        let (env, mut again) = verify_event("Lena Muster - Lied.mkv", false);
        again.source_sha256 = Some(marker.sha256.unwrap().as_str().try_into().unwrap());
        let em2 = MemoryEmitter::new();
        fx.handle(&(env, again), &q, &em2).await.unwrap();
        assert_eq!(fs::read_to_string(fx.root.join(placed)).unwrap(), "second");
        let types: Vec<_> = em2.sent().iter().map(|e| e.event.event_type()).collect();
        assert_eq!(types, ["trash.added", "library.reencoded"]);
    }

    #[tokio::test]
    async fn verify_with_source_sha256_without_marker_is_acknowledged_untouched() {
        let fx = fixture();
        let (em, q) = (MemoryEmitter::new(), MockQueryClient::new());
        let (env, mut verify) = verify_event("Lena Muster - Lied.mkv", false);
        verify.source_sha256 = Some("a".repeat(64).as_str().try_into().unwrap());
        fx.handle(&(env, verify), &q, &em).await.unwrap();
        assert!(fx.exists(&format!("staging/{VID}/out.mp4")));
        assert!(em.sent().is_empty());
    }

    #[tokio::test]
    async fn catalog_timeout_retries_and_moves_nothing() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new().with_error(
            "vp.catalog.video.get",
            QueryError::Timeout {
                subject: "vp.catalog.video.get".into(),
            },
        );
        let err = fx
            .handle(&verify_event("Lena Muster - Lied.mkv", true), &q, &em)
            .await
            .unwrap_err();
        assert!(matches!(err, HandlerError::Retry(_)), "{err:?}");
        assert!(fx.exists(&format!("staging/{VID}/out.mp4")));
        assert!(!fx.exists("library/jkl/Lena Muster/Lied.mp4"));
        assert!(em.sent().is_empty());
    }

    #[tokio::test]
    async fn duplicate_event_places_once_with_same_event_ids() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        let ev = verify_event("Lena Muster - Lied.mkv", false);
        fx.handle(&ev, &q, &em).await.unwrap();
        let first = em.sent();
        fx.handle(&ev, &q, &em).await.unwrap();
        assert_eq!(em.sent(), first, "no event is sent twice");
        assert!(!fx.exists("library/jkl/Lena Muster/Lied (2).mp4"));
    }

    #[tokio::test]
    async fn emit_failure_retries_and_resumes_with_same_ids() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        em.fail_after(0);
        let ev = verify_event("Lena Muster - Lied.mkv", false);
        let q = MockQueryClient::new();
        let err = fx.handle(&ev, &q, &em).await.unwrap_err();
        assert!(matches!(err, HandlerError::Retry(_)));
        em.clear_failure();
        fx.handle(&ev, &q, &em).await.unwrap();
        assert_eq!(types(&em), ["sort.completed", "trash.added"]);
    }

    #[tokio::test]
    async fn other_event_for_same_video_is_a_permanent_conflict() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        fx.handle(&verify_event("Lena Muster - Lied.mkv", false), &q, &em)
            .await
            .unwrap();
        let other = verify_event("Lena Muster - Lied.mkv", false); // neue Event-ID
        let err = fx.handle(&other, &q, &em).await.unwrap_err();
        assert!(matches!(err, HandlerError::Permanent(_)), "{err:?}");
    }

    #[tokio::test]
    async fn new_artist_from_separator_is_known_to_the_next_video() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        fx.handle(&verify_event("Neue Band - Lied.mkv", false), &q, &em)
            .await
            .unwrap();
        assert_eq!(fx.cache.snapshot().resolve("neue band"), Some("Neue Band"));
    }

    fn added_event(name: &str, key: &str) -> (Envelope, ArtistAddedV1) {
        let added: ArtistAddedV1 = serde_json::from_value(json!({
            "name": name, "match_key": key, "source": "import"
        }))
        .unwrap();
        let env = build_envelope(
            &added,
            &Source::new("catalog", "test").unwrap(),
            &EventContext::default(),
        )
        .unwrap();
        (env, added)
    }

    #[tokio::test]
    async fn new_artist_suggests_unorganized_video_without_moving_it() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        fx.handle(&verify_event("Neue Band Lied.mkv", false), &q, &em)
            .await
            .unwrap();
        assert!(fx.exists("library/_Unsortiert/Neue Band Lied.mp4"));
        let before = em.sent().len();

        let (env, added) = added_event("Neue Band", "neue band");
        handle_artist_added(&env, added, &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        let new = &em.sent()[before..];
        assert_eq!(new.len(), 1);
        let SortEvent::Suggested(s) = &new[0].event else {
            panic!("{:?}", new[0])
        };
        assert_eq!(s.video_id.0.to_string(), VID);
        assert_eq!(
            s.proposed_path.as_ref().map(|p| p.to_string()).as_deref(),
            Some("library/mno/Neue Band/Lied.mp4")
        );
        assert_eq!(new[0].causation_id, env.id);
        assert!(fx.exists("library/_Unsortiert/Neue Band Lied.mp4"));
        assert_eq!(fx.cache.snapshot().resolve("neue band"), Some("Neue Band"));
    }

    /// Emitter that blocks on `sort.unorganized` until released, to hold a placement mid-flight.
    struct GateEmitter {
        inner: MemoryEmitter,
        reached: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl SortEmitter for GateEmitter {
        async fn emit(&self, event: &SortEnvelope) -> Result<(), crate::library::EmitError> {
            if event.event.event_type() == "sort.unorganized" {
                self.reached.notify_one();
                self.release.notified().await;
            }
            self.inner.emit(event).await
        }
    }

    #[tokio::test]
    async fn artist_added_during_placement_still_suggests_the_video() {
        let fx = fixture();
        let em = GateEmitter {
            inner: MemoryEmitter::new(),
            reached: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        };
        let q = MockQueryClient::new();
        let serial = SerialLock::default();
        let ev = verify_event("Neue Band Lied.mkv", false);
        let (env, added) = added_event("Neue Band", "neue band");

        // Placement holds the lock (like `run()`) and stalls while emitting `sort.unorganized`.
        let placing = async {
            let _guard = serial.lock().await;
            handle_verify(
                &ev.0,
                ev.1.clone(),
                &q,
                &NoRemux,
                &em,
                &fx.storage,
                &fx.cfg,
                &fx.cache,
            )
            .await
        };
        let adding = on_artist_added(&serial, &env, added, &em, &fx.storage, &fx.cfg, &fx.cache);
        let releasing = async {
            em.reached.notified().await;
            // Let the artist handler run into the lock before the placement may finish.
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            em.release.notify_one();
        };
        let (placed, added, ()) = tokio::join!(placing, adding, releasing);
        placed.unwrap();
        added.unwrap();

        let suggested: Vec<_> = em
            .inner
            .sent()
            .into_iter()
            .filter(|e| e.event.event_type() == "sort.suggested")
            .collect();
        assert_eq!(suggested.len(), 1, "{:?}", types(&em.inner));
        assert_eq!(
            suggested[0]
                .video_id
                .as_ref()
                .map(|v| v.to_string())
                .as_deref(),
            Some(VID)
        );
    }

    #[tokio::test]
    async fn suggestions_can_be_disabled() {
        let mut fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        fx.handle(&verify_event("Neue Band Lied.mkv", false), &q, &em)
            .await
            .unwrap();
        fx.cfg.suggest_on_new_artist = false;
        let before = em.sent().len();
        let (env, added) = added_event("Neue Band", "neue band");
        handle_artist_added(&env, added, &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        assert_eq!(em.sent().len(), before);
        assert!(fx.cache.snapshot().resolve("neue band").is_some());
    }

    #[tokio::test]
    async fn assign_command_moves_file_and_registers_new_artist() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        fx.handle(&verify_event("Irgendwas.mkv", false), &q, &em)
            .await
            .unwrap();
        let cmd: SortAssignV1 = serde_json::from_value(json!({
            "video_id": VID, "artist": "Neue Band", "title": "Lied", "requested_by": "admin"
        }))
        .unwrap();
        let env = build_envelope(
            &cmd,
            &Source::new("catalog", "test").unwrap(),
            &EventContext::for_video(&cmd.video_id),
        )
        .unwrap();
        handle_assign(&env, cmd, &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        assert!(fx.exists("library/mno/Neue Band/Lied.mp4"));
        assert!(!fx.exists("library/_Unsortiert/Irgendwas.mp4"));
        assert_eq!(fx.cache.snapshot().resolve("neue band"), Some("Neue Band"));
        assert_eq!(&types(&em)[2..], ["artist.added", "sort.completed"]);
    }

    fn rename_cmd(title: &str) -> LibraryRenameV1 {
        serde_json::from_value(json!({
            "video_id": VID, "title": title, "requested_by": "admin"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn library_rename_command_renames_file_and_retries_on_emit_error() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let q = MockQueryClient::new();
        fx.handle(&verify_event("Lena Muster - Lied.mkv", false), &q, &em)
            .await
            .unwrap();
        let before = em.sent().len();
        let cmd = rename_cmd("Neuer Titel");
        let env = command_env(&cmd);
        em.fail_after(0);
        let err = handle_library_rename(&env, cmd.clone(), &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap_err();
        assert!(matches!(err, HandlerError::Retry(_)));
        em.clear_failure();
        handle_library_rename(&env, cmd, &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        assert!(fx.exists("library/jkl/Lena Muster/Neuer Titel.mp4"));
        assert!(!fx.exists("library/jkl/Lena Muster/Lied.mp4"));
        assert_eq!(&types(&em)[before..], ["library.moved"]);
    }

    #[tokio::test]
    async fn library_rename_of_unknown_video_sends_sort_failed_not_retry() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        let cmd = rename_cmd("Neu");
        let env = command_env(&cmd);
        handle_library_rename(&env, cmd, &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        assert_eq!(types(&em), ["sort.failed"]);
    }

    fn command_env<M: Message>(cmd: &M) -> Envelope {
        build_envelope(
            cmd,
            &Source::new("catalog", "test").unwrap(),
            &EventContext::default(),
        )
        .unwrap()
    }

    fn put_inbox(fx: &Fx, names: &[&str]) {
        for n in names {
            fx.put(&format!("inbox/{n}"), "x");
        }
    }

    #[tokio::test]
    async fn prerun_emits_exactly_one_result_with_causation_and_is_idempotent() {
        let fx = fixture();
        put_inbox(
            &fx,
            &[
                "Lena Muster - Sommerlied.mkv",
                "Neue Band - Lied.mp4",
                "Neue Band Zwei.mp4",
                "VID_0001.mp4",
                "._Neue Band - Lied.mp4",
                "readme.txt",
            ],
        );
        let cmd: ArtistPrerunV1 = serde_json::from_value(json!({"requested_by": "admin"})).unwrap();
        let env = command_env(&cmd);
        let em = MemoryEmitter::new();
        handle_artist_prerun(&env, cmd.clone(), &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        let sent = em.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].causation_id, env.id);
        assert_eq!(sent[0].video_id, None);
        crate::library::tests::assert_valid(&sent);
        let SortEvent::PrerunCompleted(r) = &sent[0].event else {
            panic!("{:?}", sent[0])
        };
        assert_eq!(r.files_scanned, 4);
        let cands: Vec<_> = r
            .candidates
            .iter()
            .map(|c| (c.name.to_string(), c.count.get(), c.known))
            .collect();
        assert_eq!(
            cands,
            [
                ("Lena Muster".to_string(), 1, true),
                ("Neue Band".to_string(), 1, false)
            ]
        );
        // "Neue Band Zwei" starts with the candidate, only VID_0001 stays over.
        assert_eq!(r.unorganized_forecast, 1);

        // Redelivery: same event ID, so JetStream drops the duplicate.
        handle_artist_prerun(&env, cmd, &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        let sent = em.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].id, sent[1].id);
        assert_ne!(*sent[0].id, *env.id);
        // Nothing was moved.
        assert!(fx.exists("inbox/Neue Band - Lied.mp4"));
    }

    #[tokio::test]
    async fn prerun_path_outside_storage_is_permanent_and_missing_folder_retries() {
        let fx = fixture();
        let em = MemoryEmitter::new();
        // A symlink inside the root that points out of it (`..` itself cannot be expressed).
        let outside = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), fx.root.join("escape")).unwrap();
        for (path, permanent) in [("escape", cfg!(unix)), ("nope", false)] {
            let cmd: ArtistPrerunV1 =
                serde_json::from_value(json!({"requested_by": "admin", "path": path})).unwrap();
            let env = command_env(&cmd);
            let err = handle_artist_prerun(&env, cmd, &em, &fx.storage, &fx.cfg, &fx.cache)
                .await
                .unwrap_err();
            assert_eq!(
                matches!(err, HandlerError::Permanent(_)),
                permanent,
                "{path}: {err}"
            );
        }
        assert!(em.sent().is_empty());
    }

    #[tokio::test]
    async fn prerun_emit_failure_is_retried() {
        let fx = fixture();
        fs::create_dir_all(fx.root.join("inbox")).unwrap();
        let cmd: ArtistPrerunV1 = serde_json::from_value(json!({"requested_by": "admin"})).unwrap();
        let env = command_env(&cmd);
        let em = MemoryEmitter::new();
        em.fail_after(0);
        let err = handle_artist_prerun(&env, cmd, &em, &fx.storage, &fx.cfg, &fx.cache)
            .await
            .unwrap_err();
        assert!(matches!(err, HandlerError::Retry(_)));
    }

    #[tokio::test]
    async fn import_adds_new_artists_with_source_import_and_skips_known() {
        let fx = fixture();
        let cmd: ArtistImportV1 = serde_json::from_value(json!({
            "requested_by": "admin",
            "artists": [
                {"name": "Neue Band", "aliases": ["NB"]},
                {"name": "lena muster", "aliases": ["LM"]},
                {"name": "Zweite Band"},
                {"name": "NEUE BAND"}
            ]
        }))
        .unwrap();
        let env = command_env(&cmd);
        let em = MemoryEmitter::new();
        handle_artist_import(&env, cmd.clone(), &em, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        let sent = em.sent();
        crate::library::tests::assert_valid(&sent);
        let added: Vec<_> = sent
            .iter()
            .map(|e| {
                let SortEvent::ArtistAdded(a) = &e.event else {
                    panic!("{:?}", e)
                };
                assert_eq!(a.source, ArtistSource::Import);
                assert_eq!(e.causation_id, env.id);
                assert_eq!(e.video_id, None);
                (
                    a.name.to_string(),
                    a.match_key.to_string(),
                    a.aliases.is_some(),
                )
            })
            .collect();
        assert_eq!(
            added,
            [
                ("Neue Band".to_string(), "neue band".to_string(), true),
                ("Zweite Band".to_string(), "zweite band".to_string(), false)
            ]
        );
        // The sorter never sends alias_added.
        assert!(sent.iter().all(|e| e.event.event_type() == "artist.added"));
        assert!(fx.cache.snapshot().resolve("zweite band").is_some());

        // Redelivery after the cache saw the artists: nothing new is emitted.
        handle_artist_import(&env, cmd, &em, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        assert_eq!(em.sent().len(), 2);
    }

    #[tokio::test]
    async fn import_redelivery_after_restart_reuses_event_ids() {
        let fx = fixture();
        let cmd: ArtistImportV1 = serde_json::from_value(json!({
            "requested_by": "admin", "artists": [{"name": "Neue Band"}, {"name": "Zweite Band"}]
        }))
        .unwrap();
        let env = command_env(&cmd);
        let em = MemoryEmitter::new();
        handle_artist_import(&env, cmd.clone(), &em, &fx.cfg, &fx.cache)
            .await
            .unwrap();
        // Fresh cache (service restarted before the catalog projected the events).
        let fresh = ArtistCache::default();
        let em2 = MemoryEmitter::new();
        handle_artist_import(&env, cmd, &em2, &fx.cfg, &fresh)
            .await
            .unwrap();
        let ids = |e: &MemoryEmitter| e.sent().iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&em), ids(&em2));
        assert_eq!(ids(&em).len(), 2);
        assert_ne!(ids(&em)[0], ids(&em)[1]);
    }
}
