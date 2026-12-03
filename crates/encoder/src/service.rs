//! NATS-Anbindung des Encoders (Design-Doc 3.3, 4.4, 6.1, 6.6, 10).
//!
//! - je unterstütztem Profil ein Work-Queue-Consumer auf `vp.encode.requested.<profil>`,
//!   begrenzt durch `parallel_jobs` (je Profil und insgesamt),
//! - vor jeder Jobannahme Speicher-Check; sonst `degraded` und Neuzustellung ohne Event,
//! - Fähigkeiten im Heartbeat ([`heartbeat_capabilities`]),
//! - `vp.job.cancel` / `vp.job.retry` (Stage `encode`/`verify`) per Broadcast-Consumer,
//! - Config-Snapshot je Job: Änderungen wirken erst auf den nächsten Job; Profile und
//!   Parallelität gelten ab Start, eine Änderung braucht einen Neustart.
//!
//! Der Job-Ablauf selbst steckt in [`crate::job::run_job`]; dieses Modul bildet dessen Ergebnis
//! auf ack/nak ab ([`disposition`]).
//!
//! **Zustellzähler:** JetStream zählt jede Zustellung, auch nach Shutdown oder
//! Infrastrukturfehlern. Daher `max_deliver = max_retries + 2`; häufige Neustarts oder eine
//! lange Speicherstörung können einen Job trotzdem früher endgültig verwerfen lassen.
//! Damit ein Video dabei nie in `ENCODING` hängen bleibt, endet die **letzte** Zustellung nie
//! still: bei Infrastrukturfehler, Shutdown-Abbruch oder Speicherausfall sendet der Encoder
//! `encode.failed` (`will_retry: false`, [`give_up`]) und bestätigt; ab v0.7 folgt kein
//! `video.rejected` mehr.
//! Stirbt der Prozess währenddessen, holt [`crate::lease::reconcile`] das beim Start nach.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::json;
use tokio::sync::Semaphore;
use vp_common::config::ConfigWatch;
use vp_common::generated::{
    EncodeProfile, EncodeRequestedV1, JobCancelV1, JobRetryV1, JobStage,
    ServiceHeartbeatV1Capabilities,
};
use vp_common::nats::{
    ConsumerSpec, DEFAULT_QUERY_TIMEOUT, Delivery, EventContext, HandlerError, Incoming,
    MemoryProcessedStore, NatsQueryClient, Publisher, get_or_create_consumer, run_consumer_gated,
    subscribe_broadcast,
};
use vp_common::paths::StorageRoot;
use vp_common::probe::{FfprobeRunner, Prober};
use vp_common::runtime::{HealthHandle, Runtime};

use crate::capabilities::{Capabilities, TokioToolInvoker, detect};
use crate::config::{Backend, EncoderConfig, ToolPaths};
use crate::job::{
    EmitError, JobDeps, JobEmitter, JobEnv, JobError, JobEvent, JobInput, JobOutcome,
    LIVENESS_INTERVAL, ToolVersions, build, check_storage, run_job,
};
use crate::lease::{self, JobLease, LeaseGuard};
use crate::runner::{CancelToken, TokioProcessRunner};
use crate::verify::FfmpegDecodeRunner;

/// Abstand des periodischen Speicher-Checks.
pub const STORAGE_CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// `ack_wait` der Work-Queue; `run_consumer_gated` sendet währenddessen alle `ack_wait / 2`
/// `in_progress`, sodass lange Jobs nicht neu zugestellt werden.
pub const ACK_WAIT: Duration = Duration::from_secs(60);

const SRC_STORAGE: &str = "storage";
const SRC_PROFILES: &str = "profiles";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ Abbruch

/// Warum ein laufender Job abgebrochen wird.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CancelReason {
    /// `vp.job.cancel` aus der UI.
    User { requested_by: String },
    /// Shutdown oder `vp.job.retry`: die Nachricht wird neu zugestellt.
    Shutdown,
}

struct Entry {
    token: CancelToken,
    reason: Mutex<Option<CancelReason>>,
}

/// Laufende Jobs dieser Instanz, nach `video_id`.
#[derive(Default)]
pub(crate) struct RunningJobs {
    jobs: Mutex<BTreeMap<String, Arc<Entry>>>,
}

/// Registrierung eines laufenden Jobs; `Drop` trägt ihn wieder aus.
pub(crate) struct RunGuard {
    owner: Arc<RunningJobs>,
    key: String,
    entry: Arc<Entry>,
}

impl RunGuard {
    pub(crate) fn token(&self) -> &CancelToken {
        &self.entry.token
    }

    pub(crate) fn reason(&self) -> Option<CancelReason> {
        lock(&self.entry.reason).clone()
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut jobs = lock(&self.owner.jobs);
        if jobs
            .get(&self.key)
            .is_some_and(|e| Arc::ptr_eq(e, &self.entry))
        {
            jobs.remove(&self.key);
        }
    }
}

impl RunningJobs {
    pub(crate) fn register(self: &Arc<Self>, video_id: &str) -> RunGuard {
        let entry = Arc::new(Entry {
            token: CancelToken::new(),
            reason: Mutex::new(None),
        });
        lock(&self.jobs).insert(video_id.to_string(), entry.clone());
        RunGuard {
            owner: self.clone(),
            key: video_id.to_string(),
            entry,
        }
    }

    fn trigger(entry: &Entry, reason: CancelReason) {
        // Der erste Grund gilt.
        lock(&entry.reason).get_or_insert(reason);
        entry.token.cancel();
    }

    /// Bricht den Job `video_id` ab, falls er hier läuft. `false`: läuft nicht auf dieser Instanz.
    pub(crate) fn cancel(&self, video_id: &str, reason: CancelReason) -> bool {
        let entry = lock(&self.jobs).get(video_id).cloned();
        entry.map(|e| Self::trigger(&e, reason)).is_some()
    }

    pub(crate) fn cancel_all(&self, reason: &CancelReason) {
        let entries: Vec<_> = lock(&self.jobs).values().cloned().collect();
        for e in entries {
            Self::trigger(&e, reason.clone());
        }
    }
}

/// `vp.job.cancel`: gilt nur für laufende Encode-Jobs dieser Instanz.
pub(crate) fn apply_cancel(running: &RunningJobs, cmd: &JobCancelV1) -> bool {
    matches!(cmd.stage, JobStage::Encode | JobStage::Verify)
        && running.cancel(
            &cmd.video_id.to_string(),
            CancelReason::User {
                requested_by: cmd.requested_by.to_string(),
            },
        )
}

/// `vp.job.retry`: läuft der Job hier, wird er abgebrochen und neu zugestellt (neuer Versuch).
/// Bei `orphaned` (der Analyzer stellt den Encode selbst neu in die Queue, #269) endet der Job
/// dagegen wie bei einem Nutzer-Abbruch (`CANCELLED`, keine Neuzustellung), damit nur die neue
/// Anfrage läuft.
/// Ein bereits abgewiesener Job liegt nicht mehr in der Work-Queue. `profile`/`reason` werden
/// hier ignoriert: abgewiesene Encodes stößt der Analyzer neu an und wertet dabei das Profil
/// aus (#127).
pub(crate) fn apply_retry(running: &RunningJobs, cmd: &JobRetryV1) -> bool {
    matches!(cmd.stage, JobStage::Encode | JobStage::Verify)
        && running.cancel(
            &cmd.video_id.to_string(),
            if cmd.orphaned {
                CancelReason::User {
                    requested_by: cmd.requested_by.to_string(),
                }
            } else {
                CancelReason::Shutdown
            },
        )
}

// ------------------------------------------------------------------ Gesundheit

/// `degraded` mit Gründen je Quelle; solange eine Quelle einen Grund hat, bleibt es gesetzt.
pub(crate) struct HealthState {
    reasons: Mutex<BTreeMap<&'static str, String>>,
    sink: Box<dyn Fn(Option<String>) + Send + Sync>,
}

impl HealthState {
    pub(crate) fn new(sink: impl Fn(Option<String>) + Send + Sync + 'static) -> Self {
        Self {
            reasons: Mutex::default(),
            sink: Box::new(sink),
        }
    }

    pub(crate) fn set(&self, source: &'static str, reason: Option<String>) {
        let mut reasons = lock(&self.reasons);
        match reason {
            Some(r) => reasons.insert(source, r),
            None => reasons.remove(source),
        };
        let joined =
            (!reasons.is_empty()).then(|| reasons.values().cloned().collect::<Vec<_>>().join("; "));
        (self.sink)(joined);
    }
}

/// Speicher prüfen und `degraded` nachführen. `Ok(())`: erreichbar.
pub(crate) async fn ensure_storage(
    storage: &StorageRoot,
    health: &HealthState,
) -> Result<(), String> {
    let s = storage.clone();
    let res = tokio::task::spawn_blocking(move || check_storage(&s))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    match res {
        Ok(()) => {
            health.set(SRC_STORAGE, None);
            Ok(())
        }
        Err(e) => {
            health.set(SRC_STORAGE, Some(format!("Freigabe nicht erreichbar: {e}")));
            Err(e)
        }
    }
}

// ------------------------------------------------------------------ Ergebnisabbildung

/// Was mit der Work-Queue-Nachricht geschieht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// Bestätigen.
    Ack,
    /// Nicht bestätigen (nak mit Backoff), Neuzustellung.
    Retry(String),
    /// Last delivery and the job did not finish: report `encode.failed` (`will_retry: false`)
    /// ([`give_up`]) instead of leaving the video in `ENCODING`.
    GiveUp(String),
    /// Benutzerabbruch: `EncodeFailed(CANCELLED)` melden, Arbeitsverzeichnis verwerfen, bestätigen.
    UserCancelled { requested_by: String },
}

pub(crate) fn disposition(
    result: &Result<JobOutcome, JobError>,
    reason: Option<CancelReason>,
    last_attempt: bool,
) -> Disposition {
    let d = disposition_inner(result, reason);
    match d {
        Disposition::Retry(r) if last_attempt => Disposition::GiveUp(r),
        d => d,
    }
}

fn disposition_inner(
    result: &Result<JobOutcome, JobError>,
    reason: Option<CancelReason>,
) -> Disposition {
    match result {
        Ok(JobOutcome::Completed { .. } | JobOutcome::Skipped) => Disposition::Ack,
        Ok(JobOutcome::Failed { will_retry: false }) => Disposition::Ack,
        Ok(JobOutcome::Failed { will_retry: true }) => {
            Disposition::Retry("Versuch fehlgeschlagen, Wiederholung".into())
        }
        Ok(JobOutcome::Cancelled) => match reason {
            Some(CancelReason::User { requested_by }) => {
                Disposition::UserCancelled { requested_by }
            }
            _ => Disposition::Retry("Abbruch (Shutdown/Neustart des Jobs)".into()),
        },
        Err(e) => Disposition::Retry(e.to_string()),
    }
}

/// Terminal report for a job NATS will not redeliver: `encode.failed` (`will_retry: false`)
/// only (v0.7: no `video.rejected`; the catalog sets `encode_status` to `FAILED`). `error` is a short code (`redelivery_exhausted`,
/// `interrupted`), `detail` the human-readable cause. Never touches `/data`; the original stays
/// in the library.
pub(crate) async fn give_up<E: JobEmitter>(
    emitter: &E,
    req: &EncodeRequestedV1,
    attempt: u64,
    error: &str,
    detail: &str,
) -> Result<(), EmitError> {
    let to_emit = |e: JobError| EmitError(e.to_string());
    let failed = build(json!({
        "video_id": req.video_id,
        "profile": req.profile,
        "attempt": attempt,
        "error": error,
        "detail": detail,
        "will_retry": false,
    }))
    .map_err(to_emit)?;
    emitter.emit(JobEvent::EncodeFailed(failed)).await
}

// ------------------------------------------------------------------ Fähigkeiten

/// Ein unterstütztes Profil mit seiner Parallelität.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProfileSlot {
    pub name: String,
    pub parallel_jobs: usize,
}

/// Ergebnis der Profilauswahl.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    pub supported: Vec<ProfileSlot>,
    /// Profil → Grund, warum es hier nicht bedient wird.
    pub skipped: Vec<(String, String)>,
}

/// Welche Profile dieser Maschine bedient werden (Name aufsteigend).
pub(crate) fn select_profiles(caps: &Capabilities, config: &EncoderConfig) -> Selection {
    let mut names: Vec<_> = config.profiles.iter().collect();
    names.sort_by(|a, b| a.0.cmp(b.0));
    let mut sel = Selection::default();
    for (name, profile) in names {
        let name = name.to_string();
        let check = Backend::from_profile(profile)
            .map_err(|e| e.to_string())
            .and_then(|b| caps.supports_profile(&b).map_err(|e| e.to_string()))
            .and_then(|()| {
                EncodeProfile::try_from(name.as_str())
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            });
        match check {
            Ok(()) => {
                let own = serde_json::to_value(profile)
                    .ok()
                    .and_then(|v| v.get("parallel_jobs").and_then(serde_json::Value::as_u64));
                let parallel = own.unwrap_or(config.parallel_jobs.get()).max(1);
                sel.supported.push(ProfileSlot {
                    name,
                    parallel_jobs: usize::try_from(parallel).unwrap_or(usize::MAX),
                });
            }
            Err(reason) => sel.skipped.push((name, reason)),
        }
    }
    sel
}

/// `<os>/<arch>` in Go-Schreibweise (`linux/amd64`, `darwin/arm64`).
pub(crate) fn platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        a => a,
    };
    format!("{os}/{arch}")
}

/// Heartbeat-Fähigkeiten aus Erkennung, Auswahl und Speicherzustand.
pub(crate) fn heartbeat_capabilities(
    caps: &Capabilities,
    selection: &Selection,
    parallel_jobs: u64,
    storage_reachable: bool,
) -> ServiceHeartbeatV1Capabilities {
    let hwaccel = [("hevc_videotoolbox", "videotoolbox"), ("hevc_qsv", "qsv")]
        .into_iter()
        .filter(|(enc, _)| caps.ffmpeg_encoders.contains(*enc))
        .map(|(_, name)| name.to_string())
        .collect();
    let mut tools = std::collections::HashMap::new();
    if let Some(v) = &caps.ffmpeg_version {
        tools.insert("ffmpeg".to_string(), v.clone());
    }
    if let Some(v) = &caps.svtav1_version {
        tools.insert("SvtAv1EncApp".to_string(), v.clone());
    }
    if let Some(v) = &caps.xav_version {
        tools.insert("xav".to_string(), v.clone());
    }
    ServiceHeartbeatV1Capabilities {
        encode_profiles: selection
            .supported
            .iter()
            .filter_map(|p| EncodeProfile::try_from(p.name.as_str()).ok())
            .collect(),
        hwaccel,
        parallel_jobs: std::num::NonZeroU64::new(parallel_jobs),
        platform: Some(platform()),
        storage_reachable: Some(storage_reachable),
        tools,
    }
}

/// Work-Queue-Spezifikation eines Profils.
pub(crate) fn work_queue_spec(profile: &str, max_retries: u64) -> ConsumerSpec {
    let mut spec = ConsumerSpec::work_queue("encoder", &format!("vp.encode.requested.{profile}"));
    spec.ack_wait = ACK_WAIT;
    spec.max_deliver = i64::try_from(max_retries.saturating_add(2)).unwrap_or(i64::MAX);
    // NATS requires max_deliver > backoff.len() (error 10116), and a non-empty backoff would
    // override `ack_wait` with backoff[0]. Redelivery delays come from `Params::backoff_for`.
    spec.backoff = Vec::new();
    spec
}

// ------------------------------------------------------------------ Events

/// Veröffentlicht die Job-Events über den `Publisher` (Ursache: die Anfrage).
pub(crate) struct NatsJobEmitter {
    publisher: Publisher,
    ctx: EventContext,
}

impl NatsJobEmitter {
    pub(crate) fn new(publisher: Publisher, cause: &vp_common::generated::Envelope) -> Self {
        Self {
            publisher,
            ctx: EventContext::caused_by(cause),
        }
    }

    /// Without a causing envelope (startup reconcile): correlated by video id.
    pub(crate) fn for_video(
        publisher: Publisher,
        video_id: &vp_common::generated::VideoId,
    ) -> Self {
        Self {
            publisher,
            ctx: EventContext::for_video(video_id),
        }
    }
}

impl JobEmitter for NatsJobEmitter {
    async fn emit(&self, ev: JobEvent) -> Result<(), EmitError> {
        let p = &self.publisher;
        let c = &self.ctx;
        let res = match &ev {
            JobEvent::Started(e) => p.publish(e, c).await,
            JobEvent::Progress(e) => {
                // Core-NATS, flüchtig: ein Fehler darf den Job nie beeinflussen.
                if let Err(err) = p.publish(e, c).await {
                    tracing::debug!(error = %err, "Fortschritt nicht gesendet");
                }
                return Ok(());
            }
            JobEvent::EncodeCompleted(e) => p.publish(e, c).await,
            JobEvent::EncodeFailed(e) => p.publish(e, c).await,
            JobEvent::VerifyCompleted(e) => p.publish(e.as_ref(), c).await,
            JobEvent::VerifyFailed(e) => p.publish(e, c).await,
            JobEvent::Skipped(e) => p.publish(e, c).await,
        };
        res.map(|_| ()).map_err(|e| EmitError(e.to_string()))
    }
}

// ------------------------------------------------------------------ Handler

struct Ctx {
    storage: StorageRoot,
    cfg: ConfigWatch<EncoderConfig>,
    versions: ToolVersions,
    tools: ToolPaths,
    workdir_root: PathBuf,
    running: Arc<RunningJobs>,
    health: Arc<HealthState>,
    handle: HealthHandle,
    publisher: Publisher,
    query: NatsQueryClient,
    global: Arc<Semaphore>,
    shutdown: tokio_util::sync::CancellationToken,
    instance: String,
}

async fn handle_encode(
    ctx: &Ctx,
    incoming: Incoming<EncodeRequestedV1>,
    delivery: Delivery,
) -> Result<(), HandlerError> {
    // 1. Speicher: sonst kein Event, nak mit Backoff; auf der letzten Zustellung dagegen
    //    Abschlussmeldung, weil NATS nicht mehr zustellt.
    if let Err(e) = ensure_storage(&ctx.storage, &ctx.health).await {
        let msg = format!("Freigabe nicht erreichbar: {e}");
        if !delivery.is_last_attempt() {
            return Err(HandlerError::Retry(msg));
        }
        let request = incoming.payload;
        let emitter = NatsJobEmitter::new(ctx.publisher.clone(), &incoming.envelope);
        return finish_give_up(ctx, &emitter, &request, delivery.attempt(), &msg).await;
    }
    // A newer `encode.requested` for this video exists (orphaned retry): this message is stale.
    let request_id = incoming.envelope.id.to_string();
    if crate::supersede::is_superseded(&ctx.storage, &incoming.payload, &request_id) {
        tracing::info!(
            video_id = incoming.payload.video_id.to_string(),
            request_id,
            "encode.requested superseded by a newer request; skipped"
        );
        return Ok(());
    }
    let _permit = ctx
        .global
        .acquire()
        .await
        .map_err(|e| HandlerError::Retry(e.to_string()))?;
    let _active = ctx.handle.job_guard();

    // 2. Snapshot: Änderungen wirken erst auf den nächsten Job.
    let env = JobEnv {
        config: ctx.cfg.current().value,
        tool_versions: ctx.versions.clone(),
        storage: ctx.storage.clone(),
        workdir_root: ctx.workdir_root.clone(),
        liveness_interval: LIVENESS_INTERVAL,
        stage_hook: None,
    };
    let request = incoming.payload;
    let video_id = request.video_id.to_string();
    let profile = request.profile.clone();
    let guard = ctx.running.register(&video_id);
    let _lease = LeaseGuard::write(
        &ctx.workdir_root,
        &JobLease {
            request: request.clone(),
            attempt: delivery.attempt(),
            max_deliver: delivery.max_deliver(),
            instance: ctx.instance.clone(),
            started_at: chrono::Utc::now().to_rfc3339(),
        },
    );
    if ctx.shutdown.is_cancelled() {
        ctx.running.cancel(&video_id, CancelReason::Shutdown);
    }

    let (ffmpeg, ffprobe) = (ctx.tools.ffmpeg.clone(), ctx.tools.ffprobe.clone());
    let deps = JobDeps {
        runner: TokioProcessRunner::new(ctx.tools.clone()),
        prober: Prober::new(FfprobeRunner::new().with_binary(ffprobe)),
        make_decoder: move |t: Duration| {
            FfmpegDecodeRunner::new(ffmpeg.clone()).with_timeout(Some(t))
        },
        query: ctx.query.clone(),
    };
    let emitter = NatsJobEmitter::new(ctx.publisher.clone(), &incoming.envelope);
    let attempt = delivery.attempt();
    let input_request = request.clone();
    let input = JobInput {
        request,
        attempt: u32::try_from(attempt).unwrap_or(u32::MAX),
    };

    let result = run_job(input, &env, &deps, &emitter, guard.token()).await;
    if let Err(JobError::StorageUnavailable(e)) = &result {
        ctx.health
            .set(SRC_STORAGE, Some(format!("Freigabe nicht erreichbar: {e}")));
    }
    match disposition(&result, guard.reason(), delivery.is_last_attempt()) {
        Disposition::Ack => Ok(()),
        Disposition::GiveUp(reason) => {
            let cause = match &result {
                Err(e) => e.to_string(),
                Ok(_) => reason,
            };
            tracing::warn!(%video_id, %cause, "Last delivery failed, giving up");
            finish_give_up(ctx, &emitter, &input_request, attempt, &cause).await
        }
        Disposition::Retry(reason) => {
            if let Err(e) = &result {
                tracing::warn!(%video_id, error = %e, "Job nicht abgeschlossen, Neuzustellung");
            }
            Err(HandlerError::Retry(format!("{video_id}: {reason}")))
        }
        Disposition::UserCancelled { requested_by } => {
            let ev = serde_json::from_value(json!({
                "video_id": video_id,
                "profile": profile,
                "attempt": attempt,
                "error": "CANCELLED",
                "detail": requested_by,
                "will_retry": false,
            }))
            .map_err(|e| HandlerError::Permanent(e.to_string()))?;
            emitter
                .emit(JobEvent::EncodeFailed(ev))
                .await
                .map_err(|e| HandlerError::Retry(e.to_string()))?;
            // Nur das lokale Arbeitsverzeichnis; `staging/` bekam nie ein Teilergebnis.
            let _ = std::fs::remove_dir_all(ctx.workdir_root.join(&video_id));
            tracing::info!(%video_id, %requested_by, "Job auf Wunsch abgebrochen");
            Ok(())
        }
    }
}

/// Last-delivery path of the handler: emit the terminal events, drop the local workdir, ack.
/// If emitting fails the consumer terminates the message; reconcile/#269 pick that up.
async fn finish_give_up<E: JobEmitter>(
    ctx: &Ctx,
    emitter: &E,
    request: &EncodeRequestedV1,
    attempt: u64,
    cause: &str,
) -> Result<(), HandlerError> {
    let video_id = request.video_id.to_string();
    match give_up(emitter, request, attempt, "redelivery_exhausted", cause).await {
        Ok(()) => {
            // Only the local workdir; never anything under /data.
            let _ = std::fs::remove_dir_all(ctx.workdir_root.join(&video_id));
            tracing::error!(%video_id, attempt, %cause, "Redeliveries exhausted, job given up");
            Ok(())
        }
        Err(e) => {
            tracing::error!(%video_id, error = %e, "Could not report exhausted job");
            Err(HandlerError::Retry(format!("{video_id}: {e}")))
        }
    }
}

fn workdir_root() -> PathBuf {
    std::env::var_os("VP_WORKDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("vp-encoder"))
}

/// Startet Consumer, Commands und Speicher-Check; läuft bis zum Shutdown.
pub async fn run(runtime: Runtime, tools: ToolPaths) -> anyhow::Result<()> {
    let storage = runtime.require_storage_root()?.clone();
    let cfg_watch = runtime.config_watch::<EncoderConfig>().await?;
    let config = cfg_watch.current().value;
    let caps = detect(&TokioToolInvoker, &tools).await;
    let selection = select_profiles(&caps, &config);
    for (name, reason) in &selection.skipped {
        tracing::info!(profile = %name, %reason, "Profil auf dieser Maschine nicht unterstützt");
    }

    let handle = runtime.health();
    let sink_handle = handle.clone();
    let health = Arc::new(HealthState::new(move |r| sink_handle.set_degraded(r)));
    if selection.supported.is_empty() {
        health.set(
            SRC_PROFILES,
            Some("kein Profil auf dieser Maschine unterstützt".into()),
        );
    }

    // Anfangszustand des Speichers, bevor Jobs angenommen werden.
    let reachable = ensure_storage(&storage, &health).await.is_ok();
    let parallel = config.parallel_jobs.get();
    handle.set_capabilities(heartbeat_capabilities(
        &caps, &selection, parallel, reachable,
    ));

    let shutdown = runtime.shutdown.clone();
    let running = Arc::new(RunningJobs::default());

    // Shutdown: laufende Jobs abbrechen (Neuzustellung), `staging/` bleibt unberührt.
    {
        let (running, shutdown) = (running.clone(), shutdown.clone());
        tokio::spawn(async move {
            shutdown.cancelled().await;
            running.cancel_all(&CancelReason::Shutdown);
        });
    }

    // Periodischer Speicher-Check, auch ohne Jobs.
    {
        let (storage, health, handle, caps, selection, shutdown) = (
            storage.clone(),
            health.clone(),
            handle.clone(),
            caps.clone(),
            Selection {
                supported: selection.supported.clone(),
                skipped: Vec::new(),
            },
            shutdown.clone(),
        );
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(STORAGE_CHECK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    () = shutdown.cancelled() => return,
                }
                let ok = ensure_storage(&storage, &health).await.is_ok();
                handle.set_capabilities(heartbeat_capabilities(&caps, &selection, parallel, ok));
            }
        });
    }

    // Hinweis bei Config-Änderungen: Profile/Parallelität gelten erst nach Neustart.
    {
        let mut rx = cfg_watch.subscribe();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() { return; }
                        tracing::info!(
                            "Konfiguration geändert: gilt ab dem nächsten Job; Profile und \
                             Parallelität erst nach Neustart"
                        );
                    }
                    () = shutdown.cancelled() => return,
                }
            }
        });
    }

    let ctx = Arc::new(Ctx {
        storage,
        cfg: cfg_watch,
        versions: ToolVersions::from_capabilities(&caps),
        tools,
        workdir_root: workdir_root(),
        running: running.clone(),
        health,
        handle,
        publisher: runtime.publisher.clone(),
        query: NatsQueryClient::new(runtime.client.clone(), DEFAULT_QUERY_TIMEOUT),
        global: Arc::new(Semaphore::new(
            usize::try_from(parallel).unwrap_or(usize::MAX),
        )),
        shutdown: shutdown.clone(),
        instance: runtime.instance().to_string(),
    });

    // Handle jobs a previous process of this instance left behind, before any consumer starts.
    let publisher = runtime.publisher.clone();
    lease::reconcile(&ctx.workdir_root, &ctx.instance, |req| {
        NatsJobEmitter::for_video(publisher.clone(), &req.video_id)
    })
    .await;

    // Work-Queue je Profil.
    for slot in &selection.supported {
        let spec = work_queue_spec(&slot.name, config.max_retries);
        let consumer = get_or_create_consumer(&runtime.js, &spec).await?;
        let (ctx, sd, gate) = (ctx.clone(), shutdown.clone(), runtime.pause_gate());
        let (name, max) = (slot.name.clone(), slot.parallel_jobs);
        tokio::spawn(async move {
            let store = MemoryProcessedStore::default();
            let handler = |incoming: Incoming<EncodeRequestedV1>, delivery: Delivery| {
                let ctx = ctx.clone();
                async move { handle_encode(&ctx, incoming, delivery).await }
            };
            if let Err(e) = run_consumer_gated(consumer, &store, handler, sd, max, gate).await {
                tracing::error!(profile = %name, error = %e, "encode-Consumer beendet");
            }
        });
    }

    // Commands (broadcast to every instance via Core subscriptions, at most once).
    let cancel_sub = subscribe_broadcast::<JobCancelV1>(&runtime.client, "vp.job.cancel").await?;
    let retry_sub = subscribe_broadcast::<JobRetryV1>(&runtime.client, "vp.job.retry").await?;
    {
        let (running, sd) = (running.clone(), shutdown.clone());
        tokio::spawn(async move {
            let store = MemoryProcessedStore::default();
            cancel_sub
                .run(
                    &store,
                    |msg: Incoming<JobCancelV1>| {
                        let running = running.clone();
                        async move {
                            if !apply_cancel(&running, &msg.payload) {
                                tracing::debug!(video_id = %msg.payload.video_id, "job.cancel: Job läuft nicht hier");
                            }
                            Ok(())
                        }
                    },
                    sd,
                    None,
                )
                .await;
        });
    }
    {
        let sd = shutdown.clone();
        tokio::spawn(async move {
            let store = MemoryProcessedStore::default();
            retry_sub
                .run(
                    &store,
                    |msg: Incoming<JobRetryV1>| {
                        let running = running.clone();
                        async move {
                            if !apply_retry(&running, &msg.payload) {
                                tracing::debug!(video_id = %msg.payload.video_id, "job.retry: Job läuft nicht hier, nichts zu tun");
                            }
                            Ok(())
                        }
                    },
                    sd,
                    None,
                )
                .await;
        });
    }

    runtime.run_until_shutdown().await?;
    Ok(())
}

#[cfg(test)]
mod tests;
