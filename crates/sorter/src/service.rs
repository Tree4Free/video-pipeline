//! Laufzeit des Sorters: Künstlerliste laden und aktuell halten, `vp.verify.completed` ablegen
//! (Design-Doc 4.3, 7.2–7.4).

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use vp_common::generated::{
    ArtistAddedV1, ArtistMergedV1, ArtistRenamedV1, CatalogVideoGetRequestV1, Envelope,
    LibraryMovedV1Reason, SortAssignV1, SorterConfig as GeneratedConfig, Ulid, VerifyCompletedV1,
};
use vp_common::message::Message;
use vp_common::nats::{
    ConsumerSpec, DEFAULT_QUERY_TIMEOUT, HandlerError, Incoming, MemoryProcessedStore,
    NatsQueryClient, QueryClient, get_or_create_consumer, run_consumer_gated,
};
use vp_common::paths::StorageRoot;
use vp_common::runtime::{HealthHandle, Runtime};

use crate::artists_cache::{ArtistCache, ArtistEvent};
use crate::emit::NatsSortEmitter;
use crate::library::{
    EmitError, LibraryEnv, LibraryError, PlaceInput, ReplacedFile, SortEmitter, SortEnvelope,
    SortEvent, assign, move_artist, place, unorganized,
};
use crate::naming::SorterConfig;
use crate::resort;

/// Serialisiert Ablage und Zuordnung, damit die Kollisionsprüfung ohne Wettlauf bleibt.
pub type SerialLock = Arc<tokio::sync::Mutex<()>>;

const LOAD_BACKOFF_START: Duration = Duration::from_secs(1);
const LOAD_BACKOFF_MAX: Duration = Duration::from_secs(30);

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
    verify: &VerifyCompletedV1,
    queries: &Q,
) -> Result<Option<ReplacedFile>, HandlerError> {
    let Some(old) = &verify.replaces_video_id else {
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

/// Behandelt ein `vp.verify.completed`. Freie Funktion, damit sie ohne NATS testbar ist.
pub async fn handle_verify<Q: QueryClient, E: SortEmitter>(
    envelope: &Envelope,
    verify: VerifyCompletedV1,
    queries: &Q,
    emitter: &E,
    storage: &StorageRoot,
    config: &GeneratedConfig,
    cache: &ArtistCache,
) -> Result<(), HandlerError> {
    let video_id = verify.video_id.0.to_string();
    let replaced = replaced_file(&verify, queries).await?;
    let env = LibraryEnv {
        storage: storage.clone(),
        config: Arc::new(SorterConfig::from(config)),
        artists: cache.snapshot(),
    };
    let input = PlaceInput {
        event_id: envelope.id.clone(),
        verify,
        replaced,
    };
    let emitter = CachingEmitter {
        inner: emitter,
        cache,
    };
    match place(&input, &env, &emitter).await {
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
            video_id: s.video_id.clone(),
            event: SortEvent::Suggested(s),
        };
        emitter
            .emit(&ev)
            .await
            .map_err(|e| HandlerError::Retry(e.to_string()))?;
    }
    Ok(())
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
pub async fn run(runtime: Runtime) -> anyhow::Result<()> {
    let storage = runtime.require_storage_root()?.clone();
    let cfg_watch = runtime.config_watch::<GeneratedConfig>().await?;
    let queries = NatsQueryClient::new(runtime.client.clone(), DEFAULT_QUERY_TIMEOUT);
    let cache = Arc::new(ArtistCache::default());
    let shutdown = runtime.shutdown.clone();

    // Consumer vor dem Laden anlegen, damit zwischenzeitliche Änderungen nicht verloren gehen;
    // sie werden erst nach dem Laden abgearbeitet.
    let added_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::broadcast("sorter", runtime.instance(), ArtistAddedV1::SUBJECT),
    )
    .await?;
    let renamed_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::broadcast("sorter", runtime.instance(), ArtistRenamedV1::SUBJECT),
    )
    .await?;
    let merged_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::broadcast("sorter", runtime.instance(), ArtistMergedV1::SUBJECT),
    )
    .await?;
    let verify_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", VerifyCompletedV1::SUBJECT),
    )
    .await?;

    let assign_consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("sorter", SortAssignV1::SUBJECT),
    )
    .await?;

    // Ohne Künstlerliste würden Videos fälschlich in `_Unsortiert` landen: nichts annehmen.
    let initial = cfg_watch.current().value;
    if !load_artists(&cache, &queries, &initial, &runtime.health(), &shutdown).await {
        // Shutdown vor dem ersten erfolgreichen Laden: sauber beenden (letzter Heartbeat).
        runtime.run_until_shutdown().await?;
        return Ok(());
    }
    let added = {
        let (cache, storage) = (cache.clone(), storage.clone());
        let (emitter, shutdown) = (NatsSortEmitter(runtime.publisher.clone()), shutdown.clone());
        let (cfg_rx, gate) = (cfg_watch.subscribe(), runtime.pause_gate());
        async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<ArtistAddedV1>, _d| {
                let cfg = cfg_rx.borrow().value.clone();
                let (cache, storage, emitter) = (&cache, &storage, &emitter);
                async move {
                    handle_artist_added(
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
            if let Err(e) =
                run_consumer_gated(added_consumer, &store, handler, shutdown, 1, gate).await
            {
                tracing::error!(subject = ArtistAddedV1::SUBJECT, error = %e, "artist consumer ended");
            }
        }
    };
    tokio::spawn(added);
    let serial: SerialLock = SerialLock::default();
    let renamed = {
        let (cache, storage, serial) = (cache.clone(), storage.clone(), serial.clone());
        let (emitter, shutdown) = (NatsSortEmitter(runtime.publisher.clone()), shutdown.clone());
        let (cfg_rx, gate) = (cfg_watch.subscribe(), runtime.pause_gate());
        async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<ArtistRenamedV1>, _d| {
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
            if let Err(e) =
                run_consumer_gated(renamed_consumer, &store, handler, shutdown, 1, gate).await
            {
                tracing::error!(subject = ArtistRenamedV1::SUBJECT, error = %e, "artist consumer ended");
            }
        }
    };
    let merged = {
        let (cache, storage, serial) = (cache.clone(), storage.clone(), serial.clone());
        let (emitter, shutdown) = (NatsSortEmitter(runtime.publisher.clone()), shutdown.clone());
        let (cfg_rx, gate) = (cfg_watch.subscribe(), runtime.pause_gate());
        async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<ArtistMergedV1>, _d| {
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
            if let Err(e) =
                run_consumer_gated(merged_consumer, &store, handler, shutdown, 1, gate).await
            {
                tracing::error!(subject = ArtistMergedV1::SUBJECT, error = %e, "artist consumer ended");
            }
        }
    };
    tokio::spawn(renamed);
    tokio::spawn(merged);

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

    let emitter = NatsSortEmitter(runtime.publisher.clone());
    let store = MemoryProcessedStore::default();
    let handler = |incoming: Incoming<VerifyCompletedV1>, _d| {
        let (cfg, cache) = (cfg_watch.current().value, cache.clone());
        let (queries, emitter, storage, serial) = (&queries, &emitter, &storage, &serial);
        async move {
            let _guard = serial.lock().await;
            handle_verify(
                &incoming.envelope,
                incoming.payload,
                queries,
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
    let (res, res_assign, shut) =
        tokio::join!(consume, consume_assign, runtime.run_until_shutdown());
    if let Err(e) = res {
        tracing::error!(error = %e, "verify.completed consumer ended");
    }
    if let Err(e) = res_assign {
        tracing::error!(error = %e, "sort.assign consumer ended");
    }
    shut?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::MemoryEmitter;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;
    use vp_common::generated::CatalogVideoGetResponseV1;
    use vp_common::nats::{EventContext, MockQueryClient, QueryError, Source, build_envelope};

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
}
