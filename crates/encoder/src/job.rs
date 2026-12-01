//! Job-Ablauf eines einzelnen `vp.encode.requested` **ohne NATS** (Design-Doc 6.1, 6.6).
//!
//! [`run_job`] plant, kodiert, verifiziert und legt das Ergebnis atomar unter
//! `staging/<video_id>/` ab. Alle Ergebnis-Events gehen über den [`JobEmitter`];
//! die NATS-Anbindung (Work-Queue, ack/nak, Heartbeat, Commands) folgt in #107.
//!
//! Zusagen:
//! - Das Original wird nie verändert.
//! - Ein laufender Job liest die Konfiguration nie erneut ([`JobEnv::config`] ist ein Snapshot).
//! - Im Staging ist nie ein halbes Ergebnis unter dem Endnamen sichtbar (`.part` + `rename`).
//! - Der SHA-256 im `vp.verify.completed` entspricht der aus dem Staging zurückgelesenen Datei.
//! - Von `encode.started` bis zum Ende sendet der Job mindestens alle [`JobEnv::liveness_interval`]
//!   (30 s) ein `vp.encode.progress` (auch während Verifikation und Staging), damit der
//!   Watchdog (#269) einen gesunden Job nie für verwaist hält. Ein Abbruch unterbricht auch
//!   Verifikation und Staging (Staging läuft in `spawn_blocking`; ein hängender
//!   `read`/`write` auf einem toten Mount lässt sich nicht unterbrechen).
//! - Infrastrukturfehler ([`JobError`]) erzeugen **keine** Events; #107 bestätigt die Nachricht dann nicht.

use std::fs::{self, File};
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256 as Hasher};
use tokio::sync::mpsc;

use vp_common::generated::{
    EncodeCompletedV1, EncodeFailedV1, EncodeProgressV1, EncodeRequestedV1, EncodeStartedV1,
    LogicalPath, Sha256, VerifyCompletedV1, VerifyFailedV1, VideoId, VideoRejectedV1,
};
use vp_common::paths::{PathError, StorageRoot};
use vp_common::probe::{ProbeInfo, ProbeRunner, Prober};

use crate::capabilities::Capabilities;
use crate::config::{Backend, EncoderConfig, EncoderConfigExt};
use crate::durable::{OsSync, SyncKind, SyncOps, sync_tolerant};
use crate::plan::{EncodePlan, PlanIo, PlanMode, plan};
use crate::runner::{CancelToken, PlanProgress, ProcessRunner, RunError, execute_plan};
use crate::verify::{
    DecodeRunner, SizeDecision, Verifier, VerifyCheck, VerifyError, VerifyExpectation, VerifyInput,
    VerifyReport,
};

/// Mindestabstand zwischen zwei Fortschrittsmeldungen.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(2);
/// Oder: so viele Prozentpunkte Änderung.
const PROGRESS_STEP_PERCENT: f64 = 1.0;
/// Untergrenze der Zeitgrenze für den Dekodier-Durchlauf.
const MIN_DECODE_TIMEOUT: Duration = Duration::from_secs(60);
/// Zeitgrenze = Vielfaches der Videodauer (mindestens [`MIN_DECODE_TIMEOUT`]).
const DECODE_TIMEOUT_FACTOR: f64 = 3.0;
const COPY_BUF: usize = 1024 * 1024;
/// Maximaler Abstand zwischen zwei Lebenszeichen (Design-Doc 6.1); deutlich unter
/// `encoding_liveness_s / 2` (Schema-Minimum 300 s).
pub const LIVENESS_INTERVAL: Duration = Duration::from_secs(30);

/// Eingabe eines Jobs.
#[derive(Debug, Clone)]
pub struct JobInput {
    pub request: EncodeRequestedV1,
    /// 1-basiert; in #107 der Zustellzähler von JetStream.
    pub attempt: u32,
}

/// Versionen der Werkzeuge (für `EncodeSettings.tool_version`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolVersions {
    pub ffmpeg: Option<String>,
    pub svtav1: Option<String>,
    pub xav: Option<String>,
}

impl ToolVersions {
    pub fn from_capabilities(caps: &Capabilities) -> Self {
        Self {
            ffmpeg: caps.ffmpeg_version.clone(),
            svtav1: caps.svtav1_version.clone(),
            xav: caps.xav_version.clone(),
        }
    }
}

/// Umgebung eines Jobs.
#[derive(Debug, Clone)]
pub struct JobEnv {
    /// Snapshot beim Jobstart. Der Job liest ihn nie erneut.
    pub config: Arc<EncoderConfig>,
    pub tool_versions: ToolVersions,
    pub storage: StorageRoot,
    /// Lokales Arbeitsverzeichnis (SSD, **nicht** unter `storage`).
    pub workdir_root: PathBuf,
    /// Maximaler Abstand zwischen zwei Lebenszeichen ([`LIVENESS_INTERVAL`]; Tests verkürzen ihn).
    pub liveness_interval: Duration,
    /// Test seam: runs at the start of the blocking staging section.
    pub stage_hook: Option<StageHook>,
}

/// Callback that runs inside the blocking staging section (test seam).
#[derive(Clone)]
pub struct StageHook(pub Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for StageHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StageHook")
    }
}

/// Austauschbare Werkzeuge. `make_decoder` erhält die Zeitgrenze für den
/// Dekodier-Durchlauf (z. B. `|t| FfmpegDecodeRunner::new(ffmpeg).with_timeout(Some(t))`).
pub struct JobDeps<R, P, F> {
    pub runner: R,
    pub prober: Prober<P>,
    pub make_decoder: F,
}

/// Ein Ergebnis-Event des Jobs. Ausschließlich generierte Typen.
#[derive(Debug, Clone, PartialEq)]
pub enum JobEvent {
    Started(EncodeStartedV1),
    Progress(EncodeProgressV1),
    EncodeCompleted(EncodeCompletedV1),
    EncodeFailed(EncodeFailedV1),
    VerifyCompleted(Box<VerifyCompletedV1>),
    VerifyFailed(VerifyFailedV1),
    Rejected(VideoRejectedV1),
}

/// Fehler beim Veröffentlichen eines Events.
#[derive(Debug, thiserror::Error)]
#[error("event konnte nicht veröffentlicht werden: {0}")]
pub struct EmitError(pub String);

/// Senke der Job-Events (in #107: NATS-`Publisher`).
pub trait JobEmitter: Sync {
    fn emit(&self, ev: JobEvent) -> impl Future<Output = Result<(), EmitError>> + Send;
}

/// Ausgang eines Jobs, der nicht an der Infrastruktur scheiterte.
#[derive(Debug, Clone, PartialEq)]
pub enum JobOutcome {
    Completed {
        staging_path: LogicalPath,
    },
    /// Versuch gescheitert; `will_retry` sagt, ob ein weiterer Versuch folgt.
    Failed {
        will_retry: bool,
    },
    /// Endgültig abgewiesen (`vp.video.rejected` wurde emittiert).
    Rejected,
    Cancelled,
}

/// Infrastrukturfehler: #107 bestätigt die Nachricht nicht (Neuzustellung).
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error("Speicher nicht verfügbar: {0}")]
    StorageUnavailable(String),
    #[error(transparent)]
    Emit(#[from] EmitError),
    #[error("Ein-/Ausgabefehler: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Verify(#[from] VerifyError),
    #[error("Event ungültig: {0}")]
    Event(String),
}

/// Prüft, dass die Wurzel erreichbar ist und `staging/` beschreibbar.
pub fn check_storage(storage: &StorageRoot) -> Result<(), JobError> {
    let unavailable = |e: std::io::Error| JobError::StorageUnavailable(e.to_string());
    if !storage.root().is_dir() {
        return Err(JobError::StorageUnavailable(format!(
            "{} ist kein Verzeichnis",
            storage.root().display()
        )));
    }
    let staging = storage.root().join("staging");
    fs::create_dir_all(&staging).map_err(unavailable)?;
    // Unbenannte Temp-Datei: beschreibbar? Wird vom System entfernt, nichts bleibt liegen.
    tempfile::tempfile_in(&staging).map_err(unavailable)?;
    Ok(())
}

/// Kopiert `src` nach `dir/<name>` über `<name>.part` und atomares `rename`.
/// Gibt den SHA-256 (hex) zurück. Ein vorhandenes Ziel wird ersetzt.
///
/// Auf SMB-Mounts (macOS) liefert `sync_all` (`F_FULLFSYNC`) `ENOTSUP`; siehe
/// [`crate::durable`]. Deshalb wird die `.part`-Datei vor dem `rename` zurückgelesen
/// und gegen den SHA-256 der Quellbytes geprüft.
fn stage_file(
    src: &Path,
    dir: &Path,
    name: &std::ffi::OsStr,
    cancel: &CancelToken,
) -> Result<String, std::io::Error> {
    stage_file_with(
        src,
        dir,
        name,
        &OsSync,
        &crate::durable::SYNC_UNSUPPORTED_WARNED,
        &|| cancel.is_cancelled(),
    )
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn stage_file_with(
    src: &Path,
    dir: &Path,
    name: &std::ffi::OsStr,
    sync: &impl SyncOps,
    warned: &AtomicBool,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, std::io::Error> {
    let check_cancel = || {
        if cancelled() {
            Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "staging cancelled",
            ))
        } else {
            Ok(())
        }
    };
    fs::create_dir_all(dir)?;
    let dest = dir.join(name);
    let mut part_name = name.to_os_string();
    part_name.push(".part");
    let part = dir.join(part_name);

    let copy = || -> Result<String, std::io::Error> {
        let mut input = File::open(src)?;
        let mut out = File::create(&part)?;
        let mut hasher = Hasher::new();
        let mut buf = vec![0u8; COPY_BUF];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            check_cancel()?;
        }
        let expected = hex(&hasher.finalize());
        sync_tolerant(SyncKind::File, &part, sync.sync_file(&out), warned)?;
        drop(out);

        // Read back what the (possibly network) filesystem actually holds.
        let mut check = File::open(&part)?;
        let mut hasher = Hasher::new();
        loop {
            let n = check.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            check_cancel()?;
        }
        let got = hex(&hasher.finalize());
        if got != expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("staged copy hash mismatch: expected {expected}, got {got}"),
            ));
        }
        drop(check);

        check_cancel()?;
        fs::rename(&part, &dest)?;
        sync_tolerant(SyncKind::Dir, dir, sync.sync_dir(dir), warned)?;
        Ok(expected)
    };
    copy().inspect_err(|_| {
        // Eigene Temp-Datei aufräumen; der Endname wurde nie angelegt.
        let _ = fs::remove_file(&part);
    })
}

/// Legt `src` unter `staging/<video_id>/<Dateiname>` ab (siehe [`stage_file`]).
pub fn publish_to_staging(
    src: &Path,
    storage: &StorageRoot,
    video_id: &VideoId,
    cancel: &CancelToken,
) -> Result<(LogicalPath, Sha256), JobError> {
    let name = src.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Quelle ohne Dateinamen")
    })?;
    let dir = storage.root().join("staging").join(video_id.to_string());
    let hex = stage_file(src, &dir, name, cancel)?;
    let logical = storage
        .to_logical(&dir.join(name))
        .map_err(|e: PathError| JobError::Event(e.to_string()))?;
    let sha = Sha256::try_from(hex.as_str()).map_err(|e| JobError::Event(e.to_string()))?;
    Ok((logical, sha))
}

pub(crate) fn build<T: DeserializeOwned>(v: Value) -> Result<T, JobError> {
    serde_json::from_value(v).map_err(|e| JobError::Event(e.to_string()))
}

/// `video.rejected` for the original described by `req`, emitted by the encoder.
pub(crate) fn rejected_event(
    req: &EncodeRequestedV1,
    reason: &str,
    detail: &str,
) -> Result<VideoRejectedV1, JobError> {
    build(json!({
        "video_id": req.video_id,
        "path": req.path,
        "original_name": req.original_name,
        "inbox_relpath": req.inbox_relpath,
        "reason": reason,
        "service": "encoder",
        "detail": detail,
    }))
}

fn io_err(msg: impl Into<String>) -> JobError {
    JobError::Io(std::io::Error::other(msg.into()))
}

struct Job<'a, E> {
    input: &'a JobInput,
    config: Arc<EncoderConfig>,
    emitter: &'a E,
    liveness_interval: Duration,
    /// Time of the last event sent (any kind).
    last_signal: Mutex<Instant>,
    /// Percent of the last progress event; liveness ticks repeat it.
    last_pct: Mutex<f64>,
}

impl<E: JobEmitter> Job<'_, E> {
    fn set_pct(&self, pct: f64) {
        *self.last_pct.lock().unwrap() = pct;
    }

    /// Runs `fut` and emits a bare `encode.progress` whenever nothing was sent for
    /// half a liveness interval (so the gap never exceeds the interval). Emission
    /// errors are ignored: progress is volatile.
    async fn with_liveness<F: Future>(&self, fut: F) -> F::Output {
        let half = (self.liveness_interval / 2).max(Duration::from_millis(1));
        let mut tick = tokio::time::interval(half);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await; // the first tick completes immediately
        tokio::pin!(fut);
        loop {
            tokio::select! {
                out = &mut fut => return out,
                _ = tick.tick() => {
                    let quiet = self.last_signal.lock().unwrap().elapsed() >= half;
                    if !quiet {
                        continue;
                    }
                    let pct = *self.last_pct.lock().unwrap();
                    if let Ok(ev) = build(json!({
                        "video_id": self.req().video_id,
                        "profile": self.profile(),
                        "attempt": self.attempt(),
                        "percent": pct,
                    })) {
                        let _ = self.emit(JobEvent::Progress(ev)).await;
                    }
                }
            }
        }
    }

    fn req(&self) -> &EncodeRequestedV1 {
        &self.input.request
    }

    fn attempt(&self) -> u64 {
        u64::from(self.input.attempt.max(1))
    }

    fn will_retry(&self) -> bool {
        self.attempt() <= self.config.max_retries
    }

    fn profile(&self) -> Value {
        json!(self.req().profile)
    }

    async fn emit(&self, ev: JobEvent) -> Result<(), JobError> {
        *self.last_signal.lock().unwrap() = Instant::now();
        self.emitter.emit(ev).await.map_err(JobError::from)
    }

    async fn reject(&self, reason: &str, detail: &str) -> Result<(), JobError> {
        let ev = rejected_event(self.req(), reason, detail)?;
        self.emit(JobEvent::Rejected(ev)).await
    }

    /// Encoding-Fehler. `permanent` unterdrückt Wiederholungen (z. B. unbekanntes Profil).
    async fn fail_encode(
        &self,
        error: &str,
        detail: String,
        permanent: bool,
    ) -> Result<JobOutcome, JobError> {
        let will_retry = !permanent && self.will_retry();
        let ev = build(json!({
            "video_id": self.req().video_id,
            "profile": self.profile(),
            "attempt": self.attempt(),
            "error": error,
            "detail": detail,
            "will_retry": will_retry,
        }))?;
        self.emit(JobEvent::EncodeFailed(ev)).await?;
        if will_retry {
            return Ok(JobOutcome::Failed { will_retry });
        }
        self.reject("ENCODE_FAILED", &detail).await?;
        Ok(JobOutcome::Rejected)
    }

    async fn fail_verify(
        &self,
        checks: &[VerifyCheck],
        detail: String,
    ) -> Result<JobOutcome, JobError> {
        let will_retry = self.will_retry();
        let ev = build(json!({
            "video_id": self.req().video_id,
            "profile": self.profile(),
            "attempt": self.attempt(),
            "failed_checks": checks,
            "detail": detail,
            "will_retry": will_retry,
        }))?;
        self.emit(JobEvent::VerifyFailed(ev)).await?;
        if will_retry {
            return Ok(JobOutcome::Failed { will_retry });
        }
        self.reject("VERIFY_FAILED", &detail).await?;
        Ok(JobOutcome::Rejected)
    }

    /// Führt `plan` aus und meldet gedrosselten Fortschritt.
    async fn execute<R: ProcessRunner>(
        &self,
        runner: &R,
        plan: &EncodePlan,
        cancel: &CancelToken,
    ) -> Result<Result<(), RunError>, JobError> {
        let (tx, mut rx) = mpsc::unbounded_channel::<PlanProgress>();
        let exec = async {
            let mut cb = move |p: PlanProgress| {
                let _ = tx.send(p);
            };
            execute_plan(runner, plan, &mut cb, cancel).await
        };
        let drain = async {
            let mut last_at: Option<Instant> = None;
            let mut last_pct = f64::NEG_INFINITY;
            while let Some(p) = rx.recv().await {
                let Some(overall) = p.overall else { continue };
                let pct = (overall * 100.0).clamp(0.0, 100.0);
                let due = last_at.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL)
                    || pct - last_pct >= PROGRESS_STEP_PERCENT;
                if !due {
                    continue;
                }
                last_at = Some(Instant::now());
                last_pct = pct;
                self.set_pct(pct);
                let ev = build(json!({
                    "video_id": self.req().video_id,
                    "profile": self.profile(),
                    "attempt": self.attempt(),
                    "percent": pct,
                    "fps": p.step.fps,
                    "encoded_s": p.step.out_time_s,
                }))?;
                self.emit(JobEvent::Progress(ev)).await?;
            }
            Ok::<(), JobError>(())
        };
        let (res, drained) = tokio::join!(exec, drain);
        drained?;
        Ok(res)
    }
}

/// `EncodeSettings` (Event-Schema) aus dem Plan.
fn settings_json(plan: &EncodePlan, backend: &Backend, versions: &ToolVersions) -> Value {
    let (tool, version) = match plan.backend {
        "svtav1-essential" => ("svtav1-essential", &versions.svtav1),
        "xav" => ("xav", &versions.xav),
        _ => ("ffmpeg", &versions.ffmpeg),
    };
    let mut params = Map::new();
    if plan.mode == PlanMode::Encode {
        let raw = match backend {
            Backend::SvtAv1Essential(p) => serde_json::to_value(p),
            Backend::Xav(p) => serde_json::to_value(p),
            Backend::Ffmpeg(p) => serde_json::to_value(p),
            Backend::Remux => Ok(Value::Null),
        };
        if let Ok(Value::Object(map)) = raw {
            for (k, v) in map {
                if k != "tool" && matches!(v, Value::Bool(_) | Value::Number(_) | Value::String(_))
                {
                    params.insert(k, v);
                }
            }
        }
    }
    json!({
        "tool": tool,
        "tool_version": version.clone().unwrap_or_else(|| "unknown".into()),
        "args": plan.command_lines(),
        "params": params,
    })
}

fn warnings_json(plan: &EncodePlan, kept_original_larger: bool) -> Vec<Value> {
    let mut out: Vec<Value> = plan
        .warnings
        .iter()
        .map(|w| {
            let code = serde_json::to_value(w)
                .ok()
                .and_then(|v| v.get("code").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| "WARNING".into());
            json!({ "code": code, "message": w.to_string() })
        })
        .collect();
    if kept_original_larger {
        out.push(json!({
            "code": "KEPT_ORIGINAL_LARGER",
            "message": "Encoding war größer als das Original, nur umgepackt",
        }));
    }
    out
}

fn decode_timeout(source: &ProbeInfo) -> Duration {
    Duration::from_secs_f64((source.duration_s * DECODE_TIMEOUT_FACTOR).max(0.0))
        .max(MIN_DECODE_TIMEOUT)
}

fn prepare_workdir(dir: &Path) -> std::io::Result<()> {
    // Nur das lokale Arbeitsverzeichnis des Jobs (SSD), nie etwas unter `/data`.
    match fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::create_dir_all(dir)
}

/// Stages the sidecars first and the result last (the sorter looks at `out.*`) in one
/// blocking task, so the async runtime is never blocked by file I/O.
async fn stage_all(
    sidecars: Vec<PathBuf>,
    output: PathBuf,
    storage: StorageRoot,
    video_id: VideoId,
    cancel: CancelToken,
    hook: Option<StageHook>,
) -> Result<(LogicalPath, Sha256), JobError> {
    tokio::task::spawn_blocking(move || {
        if let Some(h) = hook {
            (h.0)();
        }
        let staging_dir = storage.root().join("staging").join(video_id.to_string());
        for sidecar in &sidecars {
            let name = sidecar
                .file_name()
                .ok_or_else(|| io_err("Sidecar ohne Dateinamen"))?;
            stage_file(sidecar, &staging_dir, name, &cancel)?;
        }
        publish_to_staging(&output, &storage, &video_id, &cancel)
    })
    .await
    .map_err(|e| io_err(format!("staging task failed: {e}")))?
}

/// Führt einen Job (einen Versuch) vollständig aus.
///
/// Ablauf nach Design-Doc 6.1: Speicher prüfen → Arbeitsverzeichnis → Plan →
/// `Started` → Encoding → `EncodeCompleted` → Verifikation → Staging →
/// `VerifyCompleted`. Fehlgeschlagene Versuche melden `EncodeFailed`/`VerifyFailed`
/// mit `will_retry = attempt <= max_retries`; der letzte zusätzlich `Rejected`.
pub async fn run_job<R, D, P, F, E>(
    input: JobInput,
    env: &JobEnv,
    deps: &JobDeps<R, P, F>,
    emitter: &E,
    cancel: &CancelToken,
) -> Result<JobOutcome, JobError>
where
    R: ProcessRunner,
    D: DecodeRunner,
    P: ProbeRunner + Clone,
    F: Fn(Duration) -> D + Sync,
    E: JobEmitter,
{
    check_storage(&env.storage)?;

    let job = Job {
        input: &input,
        config: Arc::clone(&env.config),
        emitter,
        liveness_interval: env.liveness_interval,
        last_signal: Mutex::new(Instant::now()),
        last_pct: Mutex::new(0.0),
    };
    let config = Arc::clone(&job.config);
    let req = job.req();

    let workdir = env.workdir_root.join(req.video_id.to_string());
    prepare_workdir(&workdir)?;

    let original = match env.storage.resolve_existing(&req.path) {
        Ok(p) => p,
        Err(e) => {
            return job
                .fail_encode("original_unavailable", e.to_string(), true)
                .await;
        }
    };
    let original_bytes = match fs::metadata(&original) {
        Ok(m) => m.len(),
        Err(e) => {
            return job
                .fail_encode("original_unavailable", e.to_string(), true)
                .await;
        }
    };

    let source = match &req.source_probe {
        Some(p) => build::<ProbeInfo>(
            serde_json::to_value(p).map_err(|e| JobError::Event(e.to_string()))?,
        )?,
        None => match deps.prober.probe(&original).await {
            Ok(p) => p,
            Err(e) => return job.fail_encode("probe_failed", e.to_string(), true).await,
        },
    };
    if source.duration_s <= 0.0 {
        return job
            .fail_encode("unknown_duration", "Quelldauer unbekannt".into(), true)
            .await;
    }

    let Some(profile) = config
        .profiles
        .iter()
        .find(|(name, _)| name.as_str() == req.profile.as_str())
        .map(|(_, p)| p)
    else {
        return job
            .fail_encode(
                "unknown_profile",
                format!("Profil `{}`", *req.profile),
                true,
            )
            .await;
    };
    let backend = match Backend::from_profile(profile) {
        Ok(b) => b,
        Err(e) => {
            return job
                .fail_encode("invalid_profile", e.to_string(), true)
                .await;
        }
    };
    let io = PlanIo {
        input: original.clone(),
        workdir: workdir.clone(),
    };
    let mut encode_plan = match plan(&backend, &source, &config, &io) {
        Ok(p) => p,
        Err(e) => return job.fail_encode("plan_failed", e.to_string(), true).await,
    };

    job.emit(JobEvent::Started(build(json!({
        "video_id": req.video_id,
        "profile": job.profile(),
        "attempt": job.attempt(),
        "path": req.path,
    }))?))
    .await?;

    let verifier = Verifier::new(
        (deps.make_decoder)(decode_timeout(&source)),
        deps.prober.clone(),
        config.verify_settings(),
        config.keep_original_if_larger,
    );

    let started = Instant::now();
    let mut kept_original_larger = false;
    let mut used_backend = backend;
    let verified = loop {
        job.set_pct(0.0);
        let executed = job
            .with_liveness(job.execute(&deps.runner, &encode_plan, cancel))
            .await?;
        match executed {
            Ok(()) => {}
            Err(RunError::Cancelled) => return Ok(JobOutcome::Cancelled),
            Err(e) => return job.fail_encode("encode_failed", e.detail(), false).await,
        }
        job.set_pct(100.0);
        let size_bytes = fs::metadata(&encode_plan.output)?.len();
        let encode_seconds = started.elapsed().as_secs_f64();
        let remux_only = encode_plan.mode == PlanMode::Remux;
        job.emit(JobEvent::EncodeCompleted(build(json!({
            "video_id": req.video_id,
            "profile": job.profile(),
            "attempt": job.attempt(),
            "encode_seconds": encode_seconds,
            "size_bytes": size_bytes,
            "remux_only": remux_only,
            "settings": settings_json(&encode_plan, &used_backend, &env.tool_versions),
        }))?))
        .await?;

        if cancel.is_cancelled() {
            return Ok(JobOutcome::Cancelled);
        }
        let Some(expect) =
            VerifyExpectation::from_plan(&encode_plan, &source, &config.verify_settings())
        else {
            return job
                .fail_encode("unknown_duration", "Quelldauer unbekannt".into(), true)
                .await;
        };
        crate::devfaults::corrupt_output_if_marked(
            req.original_name.as_str(),
            &encode_plan.output,
        )?;
        let verify = job.with_liveness(verifier.verify(VerifyInput {
            original: &original,
            original_bytes,
            result: &encode_plan.output,
            mode: encode_plan.mode,
            expect: &expect,
        }));
        let report = tokio::select! {
            r = verify => r?,
            () = cancel.cancelled() => return Ok(JobOutcome::Cancelled),
        };
        match report {
            VerifyReport::Failed {
                failed_checks,
                detail,
            } => return job.fail_verify(&failed_checks, detail).await,
            VerifyReport::Passed { size, result, .. } => {
                if size == SizeDecision::RemuxOriginal && encode_plan.mode == PlanMode::Encode {
                    // Ergebnis verwerfen, Original nur umpacken und erneut verifizieren.
                    let _ = fs::remove_file(&encode_plan.output);
                    used_backend = Backend::Remux;
                    kept_original_larger = true;
                    encode_plan = match plan(&Backend::Remux, &source, &config, &io) {
                        Ok(p) => p,
                        Err(e) => {
                            return job.fail_encode("plan_failed", e.to_string(), true).await;
                        }
                    };
                    continue;
                }
                break (result, encode_seconds);
            }
        }
    };
    let (result_probe, encode_seconds) = verified;

    if cancel.is_cancelled() {
        return Ok(JobOutcome::Cancelled);
    }

    // Staging: Sidecars zuerst, das Ergebnis zuletzt (der Sorter schaut auf `out.*`).
    let staged = job
        .with_liveness(stage_all(
            encode_plan.sidecars.clone(),
            encode_plan.output.clone(),
            env.storage.clone(),
            req.video_id.clone(),
            cancel.clone(),
            env.stage_hook.clone(),
        ))
        .await;
    let (staging_path, sha256) = match staged {
        Ok(v) => v,
        Err(JobError::Io(e))
            if e.kind() == std::io::ErrorKind::Interrupted && cancel.is_cancelled() =>
        {
            return Ok(JobOutcome::Cancelled);
        }
        Err(e) => return Err(e),
    };

    job.emit(JobEvent::VerifyCompleted(Box::new(build(json!({
        "video_id": req.video_id,
        "profile": job.profile(),
        "path": staging_path,
        "sha256": sha256,
        "result": result_probe,
        "settings": settings_json(&encode_plan, &used_backend, &env.tool_versions),
        "encode_seconds": encode_seconds,
        "remux_only": encode_plan.mode == PlanMode::Remux,
        "warnings": warnings_json(&encode_plan, kept_original_larger),
        "original_name": req.original_name,
        "inbox_relpath": req.inbox_relpath,
        "original_path": req.path,
        "replaces_video_id": req.replaces_video_id,
    }))?)))
    .await?;

    if let Err(e) = fs::remove_dir_all(&workdir) {
        tracing::warn!(%e, dir = %workdir.display(), "Arbeitsverzeichnis nicht entfernt");
    }
    Ok(JobOutcome::Completed { staging_path })
}

#[cfg(test)]
mod tests;
