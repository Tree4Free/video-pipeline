//! Verdrahtung des Analyzers: Konfiguration, Watcher, `vp.file.available`, Wiederanlauf, Defer-Wiederholung.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use tokio_util::sync::CancellationToken;
use vp_common::generated::{
    AnalyzerConfig, CatalogConfig, DuplicateResolveV1, EncodeSelectV1, EncoderConfig,
    FileAvailableV1, JobRetryV1, JobStage, MatchCompletedV1, ServiceName, SortCompletedV1,
    SortUnorganizedV1, StuckJobsWatchdogConfig, VideoRejectedV1,
};
use vp_common::message::Message;
use vp_common::nats::{
    ConsumerSpec, DEFAULT_QUERY_TIMEOUT, HandlerError, MemoryProcessedStore, NatsQueryClient,
    get_or_create_consumer, run_consumer_gated, subscribe_broadcast,
};
use vp_common::probe::{FfprobeRunner, Prober};
use vp_common::runtime::{HealthHandle, Runtime};

use crate::decide::{DecideConfig, DecideError, Decider};
use crate::encode::Sorted;
use crate::inbox::{
    DegradedReasons, InboxLoop, REASON_CROSS_DEVICE, REASON_PROBE_DEFER, run_inbox_loop,
};
use crate::ingest::{
    IngestError, IngestInput, IngestOutcome, Ingestor, NatsEmit, RetryRejectOutcome, error_chain,
};
use crate::protected::ProtectedDirs;
use crate::quality::QualityConfig;
use crate::rejects::RejectRules;
use crate::watcher::{self, WatcherConfig};

type LiveIngestor = Ingestor<NatsEmit, FfprobeRunner>;
type LiveDecider = Decider<NatsEmit, NatsQueryClient, FfprobeRunner>;

/// Everything the sort consumers need to build a [`DecideConfig`].
struct SortedCtx {
    decider: Arc<LiveDecider>,
    analyzer: Arc<vp_common::config::ConfigWatch<AnalyzerConfig>>,
    encoder: Arc<vp_common::config::ConfigWatch<EncoderConfig>>,
    catalog: Arc<vp_common::config::ConfigWatch<CatalogConfig>>,
}

/// Wartezeiten vor erneuten Probe-Versuchen; danach bleibt es bei der letzten.
pub const DEFER_BACKOFF: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

/// Wartezeiten nach Rechtefehlern (#418); das Intervall wird gedeckelt, nicht die Versuchszahl.
pub const PERMISSION_BACKOFF: [Duration; 3] = [
    Duration::from_secs(60),
    Duration::from_secs(300),
    Duration::from_secs(600),
];

fn configured_protected_dirs(cfg: &AnalyzerConfig) -> Vec<String> {
    cfg.inbox
        .as_ref()
        .map(|i| i.protected_dirs.iter().map(|p| p.to_string()).collect())
        .unwrap_or_default()
}

fn rules_from(cfg: &AnalyzerConfig) -> RejectRules {
    let inbox = cfg.inbox.clone().unwrap_or_default();
    let probe = cfg.probe.clone().unwrap_or_default();
    RejectRules::new(
        inbox.extensions.iter().map(|e| e.as_str()),
        probe.min_duration_s,
    )
}

/// Entscheidungs-Konfiguration aus Analyzer- und Encoder-Konfiguration. Ungültige
/// Qualitätskonfiguration fällt mit Warnung auf die Startwerte zurück.
fn decide_config(
    analyzer: &AnalyzerConfig,
    encoder: &EncoderConfig,
    catalog: &CatalogConfig,
) -> DecideConfig {
    let quality = analyzer
        .quality_comparison
        .as_ref()
        .and_then(|q| serde_json::to_value(q).ok())
        .and_then(|v| serde_json::from_value::<QualityConfig>(v).ok())
        .filter(|q| match q.validate() {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "quality_comparison ungültig, Startwerte gelten");
                false
            }
        })
        .unwrap_or_default();
    DecideConfig {
        rules: analyzer.profile_rules.clone(),
        default_profile: encoder.default_profile.to_string(),
        profiles: encoder.profiles.keys().map(|k| (**k).clone()).collect(),
        quality,
        encode_policy: analyzer.encode_policy.clone().unwrap_or_default(),
        max_auto_retries: catalog
            .stuck_jobs
            .as_ref()
            .and_then(|s| s.watchdog.as_ref())
            .map_or_else(
                || StuckJobsWatchdogConfig::default().max_auto_retries,
                |w| w.max_auto_retries,
            )
            .clamp(0, i64::from(u32::MAX)) as u32,
    }
}

fn watcher_config(
    root: &std::path::Path,
    cfg: &AnalyzerConfig,
    protected_dirs: ProtectedDirs,
) -> WatcherConfig {
    let inbox = cfg.inbox.clone().unwrap_or_default();
    let mut w = WatcherConfig::new(root.join("inbox"));
    w.protected_dirs = protected_dirs;
    w.stability_period = Duration::from_secs(inbox.stability_period_s.get());
    w.full_scan_interval = Duration::from_secs(inbox.full_scan_interval_s.max(1) as u64);
    w.cleanup_delay = Duration::from_secs(inbox.cleanup_empty_dirs_after_s);
    w
}

/// Zählt anstehende Defers und meldet `degraded`, solange welche anstehen.
#[derive(Clone)]
struct DeferTracker {
    pending: Arc<AtomicUsize>,
    reasons: Arc<DegradedReasons>,
}

impl DeferTracker {
    fn update(&self, delta: isize, detail: Option<&str>) {
        let n = if delta >= 0 {
            self.pending.fetch_add(delta as usize, Ordering::SeqCst) + delta as usize
        } else {
            self.pending.fetch_sub(1, Ordering::SeqCst) - 1
        };
        self.reasons.set(
            REASON_PROBE_DEFER,
            (n > 0).then(|| {
                format!(
                    "{n} Datei(en) warten auf die Probe: {}",
                    detail.unwrap_or("ffprobe nicht verfügbar")
                )
            }),
        );
    }
}

/// Wertet ein Ergebnis aus; bei `Deferred` läuft die Wiederholung im Hintergrund.
fn handle_outcome(
    outcome: IngestOutcome,
    ingestor: &Arc<LiveIngestor>,
    tracker: &DeferTracker,
    shutdown: &CancellationToken,
) {
    let IngestOutcome::Deferred { video_id, detail } = outcome else {
        return;
    };
    tracing::warn!(%video_id, %detail, "Probe nicht möglich, Wiederholung folgt");
    tracker.update(1, Some(&detail));
    let (ingestor, tracker, shutdown) = (ingestor.clone(), tracker.clone(), shutdown.clone());
    tokio::spawn(async move {
        let mut attempt = 0usize;
        loop {
            let wait = DEFER_BACKOFF[attempt.min(DEFER_BACKOFF.len() - 1)];
            attempt += 1;
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = shutdown.cancelled() => return,
            }
            match ingestor.resume_one(&video_id).await {
                Ok(IngestOutcome::Deferred { .. }) => {}
                Ok(_) => break,
                Err(e) => tracing::error!(%video_id, error = %e, "Wiederholung fehlgeschlagen"),
            }
        }
        tracker.update(-1, None);
    });
}

/// Startet Wiederanlauf, Watcher und Consumer und läuft bis zum Shutdown.
///
/// `protected_dirs` holds the deployment's protected inbox folders; the configured ones are
/// added here and kept up to date on config changes.
pub async fn run(runtime: Runtime, protected_dirs: ProtectedDirs) -> anyhow::Result<()> {
    let root = runtime.require_storage_root()?.clone();
    let cfg_watch = runtime.config_watch::<AnalyzerConfig>().await?;
    let cfg = cfg_watch.current().value;
    protected_dirs.set_configured(configured_protected_dirs(&cfg));
    let shutdown = runtime.shutdown.clone();

    let ingestor = Arc::new(Ingestor::new(
        root.clone(),
        NatsEmit(runtime.publisher.clone()),
        Prober::new(FfprobeRunner::new()),
        runtime.source.clone(),
        rules_from(&cfg),
    ));
    let health: HealthHandle = runtime.health();
    let reasons = Arc::new(DegradedReasons::new(move |text| health.set_degraded(text)));
    let tracker = DeferTracker {
        pending: Arc::default(),
        reasons: reasons.clone(),
    };
    let inbox_cfg = cfg.inbox.clone().unwrap_or_default();
    tracing::info!(
        storage_root = %root.root().display(),
        inbox = %root.root().join("inbox").display(),
        stability_period_s = inbox_cfg.stability_period_s.get(),
        full_scan_interval_s = inbox_cfg.full_scan_interval_s,
        "analyzer inbox configuration"
    );

    // Regeländerungen gelten für neue Dateien, geschützte Ordner ab dem nächsten Aufräumen;
    // Watcher-Zeiten erst nach Neustart.
    let mut cfg_rx = cfg_watch.subscribe();
    let rules_ingestor = ingestor.clone();
    let rules_shutdown = shutdown.clone();
    let rules_protected = protected_dirs.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = cfg_rx.changed() => {
                    if changed.is_err() { break; }
                    let value = cfg_rx.borrow_and_update().value.clone();
                    rules_ingestor.set_rules(rules_from(&value));
                    rules_protected.set_configured(configured_protected_dirs(&value));
                }
                () = rules_shutdown.cancelled() => break,
            }
        }
    });

    // 1. Wiederanlauf vor Watcher und Consumer.
    let resumed = ingestor.resume_all().await.context("Wiederanlauf")?;
    tracing::info!(count = resumed.len(), "unfertige Ingests fortgesetzt");
    for outcome in resumed {
        handle_outcome(outcome, &ingestor, &tracker, &shutdown);
    }

    // 2. Inbox-Watcher, sequenzielle Übernahme.
    let stable = watcher::spawn(watcher_config(root.root(), &cfg, protected_dirs))
        .context("Inbox-Watcher")?;
    let (ing, trk, sd) = (ingestor.clone(), tracker.clone(), shutdown.clone());
    let err_reasons = reasons.clone();
    tokio::spawn(run_inbox_loop(
        stable,
        ingestor.clone(),
        runtime.pause_gate(),
        InboxLoop {
            backoff: DEFER_BACKOFF.to_vec(),
            permission_backoff: PERMISSION_BACKOFF.to_vec(),
            summary_window: Duration::from_secs(60),
            reasons: reasons.clone(),
            shutdown: shutdown.clone(),
            on_outcome: move |outcome| handle_outcome(outcome, &ing, &trk, &sd),
            on_error: move |name: &str, e: &IngestError| note_ingest_error(name, e, &err_reasons),
        },
    ));

    // 3. vp.file.available (Download-Service).
    let consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("analyzer", "vp.file.available"),
    )
    .await?;
    let (ing, trk, sd) = (ingestor.clone(), tracker.clone(), shutdown.clone());
    let gate = runtime.pause_gate();
    let store = MemoryProcessedStore::default();
    tokio::spawn(async move {
        let handler = |incoming: vp_common::nats::Incoming<FileAvailableV1>, _d| {
            let (ing, trk, sd) = (ing.clone(), trk.clone(), sd.clone());
            async move {
                let name = incoming.payload.path.to_string();
                let input = IngestInput::Available {
                    envelope: Box::new(incoming.envelope),
                    payload: incoming.payload,
                };
                match ing.ingest(input).await {
                    Ok(outcome) => {
                        handle_outcome(outcome, &ing, &trk, &sd);
                        Ok(())
                    }
                    Err(e @ (IngestError::Invalid(_) | IngestError::Path(_))) => {
                        Err(HandlerError::Permanent(format!("{name}: {e}")))
                    }
                    Err(e) => {
                        log_ingest_error(&name, &e, &trk.reasons);
                        Err(HandlerError::Retry(format!("{name}: {e}")))
                    }
                }
            }
        };
        if let Err(e) = run_consumer_gated(consumer, &store, handler, sd.clone(), 1, gate).await {
            tracing::error!(error = %e, "file.available-Consumer beendet");
        }
    });

    // 4. vp.match.completed: Duplikat-Entscheidung (Parallelität 1).
    let encoder_watch = Arc::new(runtime.config_watch::<EncoderConfig>().await?);
    // The watchdog's retry budget lives in the catalog config (#269).
    let catalog_watch = Arc::new(runtime.config_watch::<CatalogConfig>().await?);
    let cfg_watch = Arc::new(cfg_watch);
    let decider = Arc::new(Decider::new(
        root.clone(),
        NatsEmit(runtime.publisher.clone()),
        NatsQueryClient::new(runtime.client.clone(), DEFAULT_QUERY_TIMEOUT),
        Prober::new(FfprobeRunner::new()),
        runtime.source.clone(),
    ));
    let consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("analyzer", "vp.match.completed"),
    )
    .await?;
    let gate = runtime.pause_gate();
    let store = MemoryProcessedStore::default();
    let sd = shutdown.clone();
    let (resolve_cfg, resolve_encoder, resolve_catalog, resolve_decider) = (
        cfg_watch.clone(),
        encoder_watch.clone(),
        catalog_watch.clone(),
        decider.clone(),
    );
    let (sorted_cfg, sorted_encoder, sorted_catalog, sorted_decider) = (
        cfg_watch.clone(),
        encoder_watch.clone(),
        catalog_watch.clone(),
        decider.clone(),
    );
    let (retry_cfg, retry_encoder, retry_catalog, retry_decider) = (
        cfg_watch.clone(),
        encoder_watch.clone(),
        catalog_watch.clone(),
        decider.clone(),
    );
    tokio::spawn(async move {
        // Beide Watches leben so lange wie der Consumer.
        let handler = |incoming: vp_common::nats::Incoming<MatchCompletedV1>, _d| {
            let cfg = decide_config(
                &cfg_watch.current().value,
                &encoder_watch.current().value,
                &catalog_watch.current().value,
            );
            let decider = decider.clone();
            async move {
                let id = incoming.payload.video_id.0.to_string();
                match decider
                    .on_match_completed(&incoming.envelope, &incoming.payload, &cfg)
                    .await
                {
                    Ok(outcome) => {
                        tracing::info!(video_id = %id, ?outcome, "Duplikat-Entscheidung abgeschlossen");
                        Ok(())
                    }
                    Err(DecideError::Retry(e)) => Err(HandlerError::Retry(format!("{id}: {e}"))),
                    Err(DecideError::Permanent(e)) => {
                        Err(HandlerError::Permanent(format!("{id}: {e}")))
                    }
                }
            }
        };
        if let Err(e) = run_consumer_gated(consumer, &store, handler, sd, 1, gate).await {
            tracing::error!(error = %e, "match.completed-Consumer beendet");
        }
    });

    // 5. vp.duplicate.resolve: übernehmen / kein Duplikat (Parallelität 1, Design-Doc 5.8).
    let consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("analyzer", "vp.duplicate.resolve"),
    )
    .await?;
    let gate = runtime.pause_gate();
    let store = MemoryProcessedStore::default();
    let sd = shutdown.clone();
    tokio::spawn(async move {
        let handler = |incoming: vp_common::nats::Incoming<DuplicateResolveV1>, _d| {
            let cfg = decide_config(
                &resolve_cfg.current().value,
                &resolve_encoder.current().value,
                &resolve_catalog.current().value,
            );
            let decider = resolve_decider.clone();
            async move {
                let id = incoming.payload.video_id.0.to_string();
                match decider
                    .on_duplicate_resolve(&incoming.envelope, &incoming.payload, &cfg)
                    .await
                {
                    Ok(outcome) => {
                        tracing::info!(video_id = %id, ?outcome, "Duplikat-Auflösung abgeschlossen");
                        Ok(())
                    }
                    Err(DecideError::Retry(e)) => Err(HandlerError::Retry(format!("{id}: {e}"))),
                    Err(DecideError::Permanent(e)) => {
                        Err(HandlerError::Permanent(format!("{id}: {e}")))
                    }
                }
            }
        };
        if let Err(e) = run_consumer_gated(consumer, &store, handler, sd, 1, gate).await {
            tracing::error!(error = %e, "duplicate.resolve-Consumer beendet");
        }
    });

    // 5b. vp.sort.completed / vp.sort.unorganized: encode decision after the sort (parallelism 1,
    // design doc 5.6, 6.8).
    let ctx = SortedCtx {
        decider: sorted_decider,
        analyzer: sorted_cfg,
        encoder: sorted_encoder,
        catalog: sorted_catalog,
    };
    spawn_sorted_consumer::<SortCompletedV1>(&runtime, "vp.sort.completed", &ctx).await?;
    spawn_sorted_consumer::<SortUnorganizedV1>(&runtime, "vp.sort.unorganized", &ctx).await?;
    spawn_encode_select_consumer(&runtime, &ctx).await?;

    // 6. vp.job.retry: `encode` re-requests encoding (#127); `ingest`/`probe`/`hash` retry a
    // probe or hash reject (#427). Broadcast like the other services (Core subscription, at
    // most once; no per-instance consumer).
    let retry_sub = subscribe_broadcast::<JobRetryV1>(&runtime.client, "vp.job.retry").await?;
    let gate = runtime.pause_gate();
    let store = MemoryProcessedStore::default();
    let sd = shutdown.clone();
    let (ing, trk, defer_sd) = (ingestor.clone(), tracker.clone(), shutdown.clone());
    tokio::spawn(async move {
        let handler = |incoming: vp_common::nats::Incoming<JobRetryV1>| {
            let cfg = decide_config(
                &retry_cfg.current().value,
                &retry_encoder.current().value,
                &retry_catalog.current().value,
            );
            let decider = retry_decider.clone();
            let (ing, trk, sd) = (ing.clone(), trk.clone(), defer_sd.clone());
            async move {
                let id = incoming.payload.video_id.0.to_string();
                if matches!(
                    incoming.payload.stage,
                    JobStage::Ingest | JobStage::Probe | JobStage::Hash
                ) {
                    return match ing
                        .retry_reject(&incoming.envelope.id, &id, incoming.payload.stage)
                        .await
                    {
                        Ok(RetryRejectOutcome::Retried(outcome)) => {
                            tracing::info!(video_id = %id, ?outcome, "job.retry handled");
                            handle_outcome(outcome, &ing, &trk, &sd);
                            Ok(())
                        }
                        Ok(outcome) => {
                            tracing::info!(video_id = %id, ?outcome, "job.retry handled");
                            Ok(())
                        }
                        Err(e) if e.is_permanent() => {
                            Err(HandlerError::Permanent(format!("{id}: {e}")))
                        }
                        Err(e) => Err(HandlerError::Retry(format!("{id}: {e}"))),
                    };
                }
                match decider
                    .on_job_retry(&incoming.envelope, &incoming.payload, &cfg)
                    .await
                {
                    Ok(outcome) => {
                        tracing::info!(video_id = %id, ?outcome, "job.retry handled");
                        Ok(())
                    }
                    Err(DecideError::Retry(e)) => Err(HandlerError::Retry(format!("{id}: {e}"))),
                    Err(DecideError::Permanent(e)) => {
                        Err(HandlerError::Permanent(format!("{id}: {e}")))
                    }
                }
            }
        };
        retry_sub.run(&store, handler, sd, Some(gate)).await;
    });

    // 7. vp.video.rejected from the hash worker: move the file to `rejected/<id>/` (#428).
    let consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("analyzer", "vp.video.rejected"),
    )
    .await?;
    let gate = runtime.pause_gate();
    let store = MemoryProcessedStore::default();
    let (ing, sd) = (ingestor.clone(), shutdown.clone());
    tokio::spawn(async move {
        let handler = |incoming: vp_common::nats::Incoming<VideoRejectedV1>, _d| {
            let ing = ing.clone();
            async move {
                let p = &incoming.payload;
                if p.service != ServiceName::HashWorker {
                    return Ok(());
                }
                let id = p.video_id.0.to_string();
                let detail = p.detail.as_deref().unwrap_or_default();
                match ing
                    .on_hash_rejected(&incoming.envelope.id, &id, detail)
                    .await
                {
                    Ok(outcome) => {
                        tracing::info!(video_id = %id, ?outcome, "hash reject handled");
                        Ok(())
                    }
                    Err(e) if e.is_permanent() => {
                        Err(HandlerError::Permanent(format!("{id}: {e}")))
                    }
                    Err(e) => Err(HandlerError::Retry(format!("{id}: {e}"))),
                }
            }
        };
        if let Err(e) = run_consumer_gated(consumer, &store, handler, sd, 1, gate).await {
            tracing::error!(error = %e, "video.rejected consumer ended");
        }
    });

    runtime.run_until_shutdown().await?;
    Ok(())
}

/// Durable consumer `analyzer-<subject>` for a sort result; one video at a time.
async fn spawn_sorted_consumer<M>(
    runtime: &Runtime,
    subject: &str,
    ctx: &SortedCtx,
) -> anyhow::Result<()>
where
    M: Message,
    for<'a> Sorted: From<&'a M>,
{
    let consumer =
        get_or_create_consumer(&runtime.js, &ConsumerSpec::durable("analyzer", subject)).await?;
    let gate = runtime.pause_gate();
    let store = MemoryProcessedStore::default();
    let sd = runtime.shutdown.clone();
    let (decider, analyzer, encoder, catalog) = (
        ctx.decider.clone(),
        ctx.analyzer.clone(),
        ctx.encoder.clone(),
        ctx.catalog.clone(),
    );
    let subject = subject.to_owned();
    tokio::spawn(async move {
        let handler = |incoming: vp_common::nats::Incoming<M>, _d| {
            let cfg = decide_config(
                &analyzer.current().value,
                &encoder.current().value,
                &catalog.current().value,
            );
            let decider = decider.clone();
            async move {
                let sorted = Sorted::from(&incoming.payload);
                let id = sorted.video_id.0.to_string();
                match decider.on_sorted(&incoming.envelope, &sorted, &cfg).await {
                    Ok(outcome) => {
                        tracing::info!(video_id = %id, ?outcome, "encode decision handled");
                        Ok(())
                    }
                    Err(DecideError::Retry(e)) => Err(HandlerError::Retry(format!("{id}: {e}"))),
                    Err(DecideError::Permanent(e)) => {
                        Err(HandlerError::Permanent(format!("{id}: {e}")))
                    }
                }
            }
        };
        if let Err(e) = run_consumer_gated(consumer, &store, handler, sd, 1, gate).await {
            tracing::error!(error = %e, %subject, "sort consumer ended");
        }
    });
    Ok(())
}

/// Durable consumer `analyzer-encode-select`: manual encode selection, one video at a time
/// (design doc 6.8).
async fn spawn_encode_select_consumer(runtime: &Runtime, ctx: &SortedCtx) -> anyhow::Result<()> {
    let consumer = get_or_create_consumer(
        &runtime.js,
        &ConsumerSpec::durable("analyzer", "vp.encode.select"),
    )
    .await?;
    let gate = runtime.pause_gate();
    let store = MemoryProcessedStore::default();
    let sd = runtime.shutdown.clone();
    let (decider, analyzer, encoder, catalog) = (
        ctx.decider.clone(),
        ctx.analyzer.clone(),
        ctx.encoder.clone(),
        ctx.catalog.clone(),
    );
    tokio::spawn(async move {
        let handler = |incoming: vp_common::nats::Incoming<EncodeSelectV1>, _d| {
            let cfg = decide_config(
                &analyzer.current().value,
                &encoder.current().value,
                &catalog.current().value,
            );
            let decider = decider.clone();
            async move {
                let id = incoming.payload.video_id.0.to_string();
                match decider
                    .on_encode_select(&incoming.envelope, &incoming.payload, &cfg)
                    .await
                {
                    Ok(outcome) => {
                        tracing::info!(video_id = %id, ?outcome, "encode.select handled");
                        Ok(())
                    }
                    Err(DecideError::Retry(e)) => Err(HandlerError::Retry(format!("{id}: {e}"))),
                    Err(DecideError::Permanent(e)) => {
                        Err(HandlerError::Permanent(format!("{id}: {e}")))
                    }
                }
            }
        };
        if let Err(e) = run_consumer_gated(consumer, &store, handler, sd, 1, gate).await {
            tracing::error!(error = %e, "encode.select consumer ended");
        }
    });
    Ok(())
}

fn log_ingest_error(name: &str, e: &IngestError, reasons: &DegradedReasons) {
    tracing::error!(%name, kind = e.kind(), error = %error_chain(e), "Ingest fehlgeschlagen");
    note_ingest_error(name, e, reasons);
}

/// Side effects of a failed ingest (no log line: the inbox loop logs on its own).
fn note_ingest_error(name: &str, e: &IngestError, reasons: &DegradedReasons) {
    if matches!(e, IngestError::CrossDevice { .. }) {
        reasons.set(
            REASON_CROSS_DEVICE,
            Some(format!(
                "{name}: Quelle liegt auf einem anderen Dateisystem als work/ (kein Kopieren)"
            )),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_generated_quality_config_equals_local_defaults() {
        let analyzer: AnalyzerConfig = serde_json::from_value(serde_json::json!({
            "quality_comparison": {}
        }))
        .unwrap();
        let encoder: EncoderConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        let catalog: CatalogConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        let cfg = decide_config(&analyzer, &encoder, &catalog);
        assert_eq!(cfg.max_auto_retries, 2);
        assert_eq!(cfg.quality, QualityConfig::default());
        assert_eq!(cfg.default_profile, encoder.default_profile.to_string());
        assert!(cfg.rules.is_empty());
    }

    #[test]
    fn max_auto_retries_follows_catalog_watchdog_config() {
        let analyzer: AnalyzerConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        let encoder: EncoderConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        let catalog: CatalogConfig = serde_json::from_value(serde_json::json!({
            "stuck_jobs": { "watchdog": { "max_auto_retries": 5 } }
        }))
        .unwrap();
        assert_eq!(
            decide_config(&analyzer, &encoder, &catalog).max_auto_retries,
            5
        );
    }
}
