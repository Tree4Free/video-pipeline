//! Gemeinsame Laufzeit aller Rust-Services (Design-Doc 4.4, 9).
//!
//! Startablauf von [`Runtime::start`]:
//!
//! 1. NATS-Verbindung aus `VP_NATS_*` ([`NatsConfig::from_env`]), Instanzname
//!    `<service>@<host>` aus `VP_INSTANCE`/`HOSTNAME` ([`Source::from_env`])
//! 2. JetStream-Streams sicherstellen ([`ensure_streams`])
//! 3. `storage_root` prüfen (`VP_STORAGE_ROOT`, optional)
//! 4. Signalbehandlung: SIGTERM/SIGINT lösen `shutdown` aus
//! 5. Heartbeat-Task (Status `starting`, nach erfolgreichem Start `running`) und die
//!    Core-Abos auf `vp.service.pause`/`vp.service.resume` (siehe [`crate::pause`]), nur für
//!    pausierbare Dienste ([`is_pausable`])
//! 6. Log-Weiterleitung ([`crate::telemetry::forward`], #366), wenn `telemetry::init` sie
//!    eingerichtet hat: eigener `Publisher` ohne Status-Pipe, Level aus `VP_LOG_FORWARD_LEVEL`
//!
//! [`Runtime::run_until_shutdown`] wartet auf das Ende, sendet einen letzten Heartbeat mit
//! `stopping`, leert die Verbindung und schreibt danach die Status-Pipe leer (höchstens
//! [`STATUS_CLOSE_TIMEOUT`], 1 s). Jeder dieser NATS-Schritte ist zeitlich begrenzt
//! (#299): ohne erreichbaren Server endet der Prozess trotzdem. Als letzte Instanz erzwingt
//! eine Frist von [`SHUTDOWN_DEADLINE`] nach dem ersten Signal bzw. Wegfall des
//! Elternprozesses den Exit (Code [`SHUTDOWN_FORCED_EXIT_CODE`]); ein zweites Signal beendet
//! sofort.
//!
//! | Variable | Bedeutung | Default |
//! |---|---|---|
//! | `VP_NATS_URL` | NATS-Server | `nats://127.0.0.1:4222` |
//! | `VP_NATS_USER`, `VP_NATS_PASSWORD` | Zugangsdaten (nur zusammen) | – |
//! | `VP_NATS_CA_FILE` | CA-Zertifikat für `tls://` | – |
//! | `VP_STORAGE_ROOT` | Wurzel der Medienablage | – |
//! | `VP_INSTANCE` | Host-Teil des Instanznamens | `HOSTNAME`, `/etc/hostname` |
//! | `VP_HEARTBEAT_INTERVAL_S` | Heartbeat-Abstand in Sekunden | `10` |
//! | `VP_EXIT_WITH_PARENT` | `1`/`true`: geordneter Shutdown, sobald der Elternprozess endet (Mac-App); wird der Prozess direkt von `init`/`launchd` gestartet (PPID 1), endet er sofort | aus |
//! | `VP_LOG_FORWARD_LEVEL` | Mindestlevel der über NATS weitergeleiteten Logs (`off\|error\|warn\|info\|debug\|trace`), unabhängig von `RUST_LOG` (siehe [`crate::telemetry`]) | `info` |
//! | `VP_STATUS_PIPE` | absoluter Pfad einer FIFO; jedes erfolgreich veröffentlichte Event wird als JSON-Zeile `{"subject", "event"}` hineingespiegelt (nicht blockierend, verlustbehaftet; beim regulären Stop werden eingereihte Zeilen bis zu 1 s nachgeschrieben, siehe [`crate::status_pipe`]); relativer Pfad = Konfigurationsfehler, fehlender Leser = Warnung ohne Spiegel | aus |

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream;
use chrono::Utc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::{ConfigError, ConfigWatch, ServiceConfig};
use crate::generated::{
    ServiceHeartbeatV1Capabilities, ServiceHeartbeatV1Commit, ServiceName, ServicePauseV1,
    ServiceResumeV1,
};
use crate::heartbeat::{ServiceState, build_heartbeat};
use crate::nats::{
    BroadcastSubscription, EventContext, MemoryProcessedStore, NatsConfig, NatsError, Publisher,
    Source, StreamSetup, connect, ensure_streams, subscribe_broadcast, wait_connected,
};
use crate::parent::{PARENT_POLL_INTERVAL, spawn_parent_watch};
use crate::paths::{PathError, StorageRoot};
use crate::pause::{PauseGate, Target};
use crate::status_pipe::{STATUS_CLOSE_TIMEOUT, StatusMirror, StatusPipeError};
use crate::telemetry;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const TASK_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for the final `stopping` heartbeat (publish + flush) during shutdown.
const FINAL_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound for the final connection flush at the end of [`Runtime::run_until_shutdown`].
const FINAL_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound for stopping the log forwarder (final flush plus a batch in flight).
const LOG_FORWARDER_JOIN_TIMEOUT: Duration = Duration::from_secs(3);
/// Last resort: this long after the first stop request the process exits regardless of state.
pub const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(20);
/// Exit code used when the shutdown was forced (deadline or second signal).
pub const SHUTDOWN_FORCED_EXIT_CODE: i32 = 1;

/// Gemeinsame Kommandozeilen-/Env-Optionen; per `#[command(flatten)]` in die CLI des Services.
/// Die NATS-Verbindung kommt aus [`NatsConfig::from_env`], die Instanz aus [`Source::from_env`].
#[derive(Debug, Clone, clap::Args)]
pub struct RuntimeArgs {
    /// Wurzel der Medienablage (`storage_root`).
    #[arg(long, env = "VP_STORAGE_ROOT")]
    pub storage_root: Option<PathBuf>,
    /// Abstand der Heartbeats in Sekunden.
    #[arg(long, env = "VP_HEARTBEAT_INTERVAL_S", default_value_t = 10)]
    pub heartbeat_interval_s: u64,
    /// Shut down gracefully when the parent process exits (Mac app, #277).
    #[arg(
        long,
        env = "VP_EXIT_WITH_PARENT",
        default_value = "false",
        value_parser = parse_exit_with_parent,
        action = clap::ArgAction::Set
    )]
    pub exit_with_parent: bool,
    /// Absolute path of a FIFO that receives every published event as a JSON line (#303).
    #[arg(long, env = "VP_STATUS_PIPE")]
    pub status_pipe: Option<PathBuf>,
}

/// Parses `VP_EXIT_WITH_PARENT`: empty/`0`/`false`/`no`/`off`/`n`/`f` are off,
/// `1`/`true`/`yes`/`on`/`y`/`t` are on (case-insensitive); anything else is an error.
fn parse_exit_with_parent(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" | "off" | "n" | "f" => Ok(false),
        "1" | "true" | "yes" | "on" | "y" | "t" => Ok(true),
        other => Err(format!("invalid boolean value '{other}'")),
    }
}

/// Statische Angaben des Services.
#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub service: ServiceName,
    pub version: &'static str,
    /// Build commit (`env!("VP_GIT_COMMIT")`, set by `vp-build-info`): short hash, optionally
    /// `-dirty`, or `unknown`. Reported in the heartbeat (#367).
    pub commit: &'static str,
    pub stream_setup: StreamSetup,
}

impl ServiceInfo {
    /// The commit as heartbeat value; `None` if it does not match the schema pattern.
    pub fn heartbeat_commit(&self) -> Option<ServiceHeartbeatV1Commit> {
        ServiceHeartbeatV1Commit::try_from(self.commit).ok()
    }
}

/// Whether a service consumes `vp.service.pause`/`vp.service.resume`.
///
/// Must match the consumers of both subjects in `schemas/catalog.json` and `BROADCAST` in
/// `deploy/nats/gen_permissions.py`; the catalog is only a producer and is not pausable.
pub fn is_pausable(service: ServiceName) -> bool {
    matches!(
        service,
        ServiceName::Analyzer
            | ServiceName::HashWorker
            | ServiceName::Matcher
            | ServiceName::Encoder
            | ServiceName::Sorter
    )
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Nats(#[from] NatsError),
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    ConfigWatch(#[from] ConfigError),
    #[error("{0}")]
    Config(String),
    #[error(transparent)]
    StatusPipe(#[from] StatusPipeError),
}

/// Zugriff auf den Gesundheitszustand (`degraded` mit Grund).
#[derive(Clone)]
pub struct HealthHandle {
    state: Arc<ServiceState>,
}

impl HealthHandle {
    /// `Some(grund)` setzt `degraded`, `None` hebt es auf.
    pub fn set_degraded(&self, reason: Option<String>) {
        self.state.set_degraded(reason);
    }

    /// Wie [`Runtime::set_capabilities`], aber von Hintergrundtasks aus nutzbar.
    pub fn set_capabilities(&self, caps: ServiceHeartbeatV1Capabilities) {
        self.state.set_capabilities(caps);
    }

    /// Wie [`Runtime::job_guard`], aber ohne Zugriff auf die `Runtime` (klonbar in Handlern).
    pub fn job_guard(&self) -> ActiveJobGuard {
        ActiveJobGuard::new(self.state.clone())
    }
}

/// Zählt einen laufenden Job in `load.active_jobs`; `Drop` zählt zurück.
#[must_use = "der Guard zählt den Job nur, solange er lebt"]
pub struct ActiveJobGuard {
    state: Arc<ServiceState>,
}

impl ActiveJobGuard {
    pub(crate) fn new(state: Arc<ServiceState>) -> Self {
        state.job_started();
        Self { state }
    }
}

impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        self.state.job_finished();
    }
}

/// Laufende Instanz eines Services.
pub struct Runtime {
    pub client: async_nats::Client,
    pub js: jetstream::Context,
    pub publisher: Publisher,
    pub source: Source,
    pub storage_root: Option<StorageRoot>,
    /// Wird bei SIGTERM/SIGINT (oder Wegfall des Elternprozesses) ausgelöst; Services beenden daran ihre Schleifen.
    pub shutdown: CancellationToken,
    state: Arc<ServiceState>,
    heartbeat_task: JoinHandle<()>,
    tasks: Vec<JoinHandle<()>>,
    /// Closed at the end of `run_until_shutdown` so the `stopping` line is not lost.
    status_mirror: Option<StatusMirror>,
    /// Log forwarder (#366) with its own stop token: it is stopped last so that it still sends
    /// the log lines of the shutdown itself.
    log_forwarder: Option<(CancellationToken, JoinHandle<()>)>,
}

impl Runtime {
    /// Startet mit NATS-Konfiguration und Instanzname aus der Umgebung.
    pub async fn start(info: ServiceInfo, args: RuntimeArgs) -> Result<Self, RuntimeError> {
        let service = info.service.to_string();
        let source = Source::from_env(&service)?;
        let nats_cfg = NatsConfig::from_env(&service)?;
        Self::start_with(info, args, nats_cfg, source).await
    }

    /// Wie [`Runtime::start`] mit expliziter Konfiguration (Tests, eingebettete Nutzung).
    pub async fn start_with(
        info: ServiceInfo,
        args: RuntimeArgs,
        nats_cfg: NatsConfig,
        source: Source,
    ) -> Result<Self, RuntimeError> {
        // Validate before any network I/O: a bad path must fail fast.
        let status_mirror = args
            .status_pipe
            .as_deref()
            .map(StatusMirror::open)
            .transpose()?
            .flatten();
        if status_mirror.is_some() {
            tracing::info!("mirroring published events to status pipe (VP_STATUS_PIPE)");
        }
        if info.heartbeat_commit().is_none() {
            tracing::warn!(
                commit = info.commit,
                "invalid build commit, omitted from heartbeat"
            );
        }
        let client = connect(&nats_cfg).await?;
        wait_connected(&client, CONNECT_TIMEOUT).await?;
        let js = jetstream::new(client.clone());
        ensure_streams(&js, info.stream_setup).await?;
        let info_service = info.service;
        let info_commit = info.commit;
        let exit_with_parent = args.exit_with_parent;
        let storage_root = args.storage_root.map(StorageRoot::new).transpose()?;
        let publisher = Publisher::new(client.clone(), source.clone())
            .with_status_mirror(status_mirror.clone());

        let shutdown = CancellationToken::new();
        let state = Arc::new(ServiceState::default());
        let instance: Arc<str> = source.as_str().into();
        // Detached on purpose: it keeps listening for a second signal during the shutdown.
        drop(spawn_signal_handler(shutdown.clone()));
        let mut tasks = Vec::new();
        if exit_with_parent {
            tasks.push(spawn_parent_watch(shutdown.clone(), PARENT_POLL_INTERVAL));
            tracing::info!("watching parent process (VP_EXIT_WITH_PARENT)");
        }

        let target = Target {
            service: info.service,
            instance: instance.clone(),
            state: state.clone(),
        };
        // Core subscriptions (no per-instance consumers, see `nats::broadcast`). Only services
        // that consume pause/resume may subscribe; NATS permissions deny it for the others (#254).
        if is_pausable(info.service) {
            tasks.push(spawn_pause_listener(
                subscribe_broadcast::<ServicePauseV1>(&client, "vp.service.pause").await?,
                target.clone(),
                shutdown.clone(),
            ));
            tasks.push(spawn_resume_listener(
                subscribe_broadcast::<ServiceResumeV1>(&client, "vp.service.resume").await?,
                target.clone(),
                shutdown.clone(),
            ));
        } else {
            tracing::debug!(
                service = %info.service,
                "service is not pausable, skipping pause/resume subscriptions"
            );
        }

        let interval = Duration::from_secs(args.heartbeat_interval_s.max(1));
        let heartbeat_task = tokio::spawn(heartbeat_loop(
            info,
            publisher.clone(),
            instance.clone(),
            interval,
            state.clone(),
            shutdown.clone(),
        ));
        // Own publisher without status mirror: log batches must not reach the Mac app's pipe.
        let log_stop = CancellationToken::new();
        let log_forwarder = telemetry::forward::spawn_forwarder(
            Publisher::new(client.clone(), source.clone()),
            info_service,
            instance.clone(),
            log_stop.clone(),
        )
        .map(|task| (log_stop, task));
        state.set_running();
        tracing::info!(instance = %instance, commit = info_commit, "service runtime started");

        Ok(Self {
            client,
            js,
            publisher,
            source,
            storage_root,
            shutdown,
            state,
            heartbeat_task,
            tasks,
            status_mirror,
            log_forwarder,
        })
    }

    /// Instanzname `<service>@<host>`.
    pub fn instance(&self) -> &str {
        self.source.as_str()
    }

    pub fn require_storage_root(&self) -> Result<&StorageRoot, RuntimeError> {
        self.storage_root
            .as_ref()
            .ok_or_else(|| RuntimeError::Config("VP_STORAGE_ROOT ist nicht gesetzt".into()))
    }

    pub async fn config_watch<C: ServiceConfig>(&self) -> Result<ConfigWatch<C>, RuntimeError> {
        Ok(ConfigWatch::start(self.js.clone()).await?)
    }

    pub fn pause_gate(&self) -> PauseGate {
        PauseGate::new(self.state.subscribe_paused())
    }

    pub fn health(&self) -> HealthHandle {
        HealthHandle {
            state: self.state.clone(),
        }
    }

    pub fn set_capabilities(&self, caps: ServiceHeartbeatV1Capabilities) {
        self.state.set_capabilities(caps);
    }

    pub fn job_guard(&self) -> ActiveJobGuard {
        ActiveJobGuard::new(self.state.clone())
    }

    /// Waits for `shutdown`, sends the final heartbeat (`stopping`), flushes the connection and
    /// drains the status pipe (at most [`STATUS_CLOSE_TIMEOUT`]).
    ///
    /// Every NATS-dependent step is time-bounded; with NATS unreachable the steps are skipped
    /// with a warning and `Ok(())` is returned (#299).
    pub async fn run_until_shutdown(self) -> Result<(), RuntimeError> {
        self.shutdown.cancelled().await;
        tracing::info!("shutting down");
        self.state.set_stopping();
        join_or_abort("heartbeat", self.heartbeat_task).await;
        for task in self.tasks {
            join_or_abort("background", task).await;
        }
        if let Some((stop, mut task)) = self.log_forwarder {
            if self.client.connection_state() == async_nats::connection::State::Connected {
                // Final flush of the forwarder is bounded by `FINAL_FLUSH_TIMEOUT`; the extra
                // second only covers a batch that is in flight at this moment.
                stop.cancel();
                if tokio::time::timeout(LOG_FORWARDER_JOIN_TIMEOUT, &mut task)
                    .await
                    .is_err()
                {
                    tracing::warn!(task = "log-forwarder", "task did not stop in time, aborted");
                    task.abort();
                }
            } else {
                // NATS is down: nothing can be sent, and a send in flight would hold up the
                // shutdown (#299).
                task.abort();
            }
        }
        flush_bounded(&self.client, FINAL_FLUSH_TIMEOUT).await;
        if let Some(mirror) = self.status_mirror {
            // After the heartbeat task has been joined, the `stopping` line is queued.
            if let Err(e) =
                tokio::task::spawn_blocking(move || mirror.close(STATUS_CLOSE_TIMEOUT)).await
            {
                tracing::warn!(error = %e, "status pipe close task failed");
            }
        }
        Ok(())
    }
}

async fn join_or_abort(name: &'static str, mut task: JoinHandle<()>) {
    if tokio::time::timeout(TASK_JOIN_TIMEOUT, &mut task)
        .await
        .is_err()
    {
        tracing::warn!(task = name, "task did not stop in time, aborted");
        task.abort();
    }
}

/// Flushes `client` but gives up after `timeout` (`Client::flush` itself never times out while
/// the connection is down). Returns whether the flush succeeded; failures are only logged.
pub(crate) async fn flush_bounded(client: &async_nats::Client, timeout: Duration) -> bool {
    match tokio::time::timeout(timeout, client.flush()).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "final NATS flush failed");
            false
        }
        Err(_) => {
            tracing::warn!("final NATS flush skipped after {timeout:?}: NATS not reachable");
            false
        }
    }
}

static DEADLINE_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Requests a graceful stop from outside the token's owners (signal, parent loss): cancels
/// `shutdown` and arms the hard shutdown deadline once. Plain `shutdown.cancel()` (tests,
/// in-process use) deliberately does not arm it.
pub(crate) fn request_stop(shutdown: &CancellationToken) {
    shutdown.cancel();
    if !DEADLINE_ARMED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        drop(arm_shutdown_deadline(SHUTDOWN_DEADLINE, || {
            tracing::error!("graceful shutdown exceeded {SHUTDOWN_DEADLINE:?}, forcing exit");
            std::process::exit(SHUTDOWN_FORCED_EXIT_CODE)
        }));
    }
}

/// Runs `on_expire` after `deadline` on a plain thread, so it fires even when the tokio
/// runtime is wedged. The thread is detached; a normal process exit ends it.
pub(crate) fn arm_shutdown_deadline(
    deadline: Duration,
    on_expire: impl FnOnce() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("shutdown-deadline".into())
        .spawn(move || {
            std::thread::sleep(deadline);
            on_expire();
        })
        .expect("spawn shutdown deadline thread")
}

fn spawn_signal_handler(shutdown: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut signals = Signals::new();
        signals.next().await;
        tracing::info!("shutdown requested by signal");
        request_stop(&shutdown);
        signals.next().await;
        tracing::warn!("second signal received, forcing exit");
        std::process::exit(SHUTDOWN_FORCED_EXIT_CODE);
    })
}

#[cfg(unix)]
struct Signals(tokio::signal::unix::Signal, tokio::signal::unix::Signal);

#[cfg(unix)]
impl Signals {
    fn new() -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        Self(
            signal(SignalKind::terminate()).expect("SIGTERM handler"),
            signal(SignalKind::interrupt()).expect("SIGINT handler"),
        )
    }

    async fn next(&mut self) {
        tokio::select! {
            _ = self.0.recv() => {},
            _ = self.1.recv() => {},
        }
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    fn new() -> Self {
        Self
    }

    async fn next(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn spawn_pause_listener(
    sub: BroadcastSubscription<ServicePauseV1>,
    target: Target,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let store = MemoryProcessedStore::new(1000);
        let handler = |msg| {
            let t = target.clone();
            async move { t.on_pause(msg).await }
        };
        sub.run(&store, handler, shutdown, None).await;
    })
}

fn spawn_resume_listener(
    sub: BroadcastSubscription<ServiceResumeV1>,
    target: Target,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let store = MemoryProcessedStore::new(1000);
        let handler = |msg| {
            let t = target.clone();
            async move { t.on_resume(msg).await }
        };
        sub.run(&store, handler, shutdown, None).await;
    })
}

async fn heartbeat_loop(
    info: ServiceInfo,
    publisher: Publisher,
    instance: Arc<str>,
    interval: Duration,
    state: Arc<ServiceState>,
    shutdown: CancellationToken,
) {
    let host = instance
        .split_once('@')
        .map_or(&*instance, |(_, h)| h)
        .to_string();
    let started_at = Utc::now();
    let ctx = EventContext::origin().with_subject(format!("service/{instance}"));
    let send = || async {
        let hb = build_heartbeat(&info, &instance, &host, started_at, interval, &state);
        if let Err(e) = publisher.publish(&hb, &ctx).await {
            tracing::warn!(error = %e, "heartbeat not sent");
        }
    };
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = ticker.tick() => send().await,
            _ = state.wake.notified() => send().await,
        }
    }
    state.set_stopping();
    if tokio::time::timeout(FINAL_HEARTBEAT_TIMEOUT, send())
        .await
        .is_err()
    {
        tracing::warn!(
            timeout_ms = FINAL_HEARTBEAT_TIMEOUT.as_millis() as u64,
            "final stopping heartbeat skipped: NATS not reachable"
        );
    }
}

#[cfg(test)]
mod pausable_tests {
    use super::*;

    #[test]
    fn is_pausable_matches_event_catalog() {
        let catalog: serde_json::Value =
            serde_json::from_str(include_str!("../../../schemas/catalog.json")).unwrap();
        let events = catalog["entries"].as_array().expect("entries");
        let variants = [
            ServiceName::Analyzer,
            ServiceName::HashWorker,
            ServiceName::Matcher,
            ServiceName::Encoder,
            ServiceName::Sorter,
            ServiceName::Catalog,
            ServiceName::Download,
        ];
        for subject in ["vp.service.pause", "vp.service.resume"] {
            let entry = events
                .iter()
                .find(|e| e["subject"] == subject)
                .unwrap_or_else(|| panic!("{subject} missing in catalog"));
            let consumers: Vec<&str> = entry["consumers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_str().unwrap())
                .collect();
            for v in variants {
                assert_eq!(
                    is_pausable(v),
                    consumers.contains(&v.to_string().as_str()),
                    "{subject}: {v}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        runtime: RuntimeArgs,
    }

    fn parse(value: Option<&str>) -> Result<bool, clap::Error> {
        let mut argv = vec!["test"];
        if let Some(v) = value {
            argv.extend(["--exit-with-parent", v]);
        }
        Cli::try_parse_from(argv).map(|c| c.runtime.exit_with_parent)
    }

    #[test]
    fn exit_with_parent_values() {
        // Flag absent: default off (the env var is not set by this test; env races are avoided
        // by passing values via the flag).
        for v in ["0", "false", "no", "off", "FALSE", ""] {
            assert!(!parse(Some(v)).unwrap(), "{v:?} should be off");
        }
        for v in ["1", "true", "yes", "on", "True"] {
            assert!(parse(Some(v)).unwrap(), "{v:?} should be on");
        }
        assert!(parse(Some("maybe")).is_err());
    }

    #[test]
    fn exit_with_parent_env_name() {
        let cmd = Cli::command();
        let arg = cmd
            .get_arguments()
            .find(|a| a.get_id() == "exit_with_parent")
            .unwrap();
        assert_eq!(arg.get_env().unwrap(), "VP_EXIT_WITH_PARENT");
    }
}

#[cfg(test)]
mod shutdown_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use super::*;
    use crate::nats::NatsConfig;

    /// A client that never connects: it points at a port nobody listens on.
    async fn disconnected_client() -> async_nats::Client {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        connect(&NatsConfig::new(format!("nats://127.0.0.1:{port}"), "t"))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn flush_bounded_times_out_without_server() {
        let client = disconnected_client().await;
        let timeout = Duration::from_millis(200);
        let started = std::time::Instant::now();
        assert!(!flush_bounded(&client, timeout).await);
        assert!(started.elapsed() < timeout + Duration::from_millis(500));
    }

    #[tokio::test]
    async fn final_heartbeat_is_bounded_without_server() {
        let client = disconnected_client().await;
        let source = Source::new("sorter", "t").unwrap();
        let publisher = Publisher::new(client, source);
        let info = ServiceInfo {
            service: ServiceName::Sorter,
            version: "test",
            commit: "unknown",
            stream_setup: StreamSetup::CreateOnly,
        };
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(heartbeat_loop(
            info,
            publisher,
            "sorter@t".into(),
            Duration::from_secs(3600),
            Arc::new(ServiceState::default()),
            shutdown.clone(),
        ));
        // Let the first (immediate) tick run into the dead connection, then cancel.
        shutdown.cancel();
        tokio::time::timeout(FINAL_HEARTBEAT_TIMEOUT + Duration::from_secs(1), task)
            .await
            .expect("heartbeat loop must end")
            .unwrap();
    }

    #[test]
    fn shutdown_deadline_fires() {
        let fired = Arc::new(AtomicBool::new(false));
        let flag = fired.clone();
        let started = Instant::now();
        arm_shutdown_deadline(Duration::from_millis(100), move || {
            flag.store(true, Ordering::SeqCst);
        })
        .join()
        .unwrap();
        assert!(fired.load(Ordering::SeqCst));
        assert!(started.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn shutdown_cancel_alone_does_not_arm_deadline() {
        // Only `request_stop` (signal / parent loss) arms the deadline; a plain token cancel,
        // as used by in-process tests, must not.
        let before = DEADLINE_ARMED.load(Ordering::SeqCst);
        let token = CancellationToken::new();
        token.cancel();
        assert_eq!(DEADLINE_ARMED.load(Ordering::SeqCst), before);
    }
}
