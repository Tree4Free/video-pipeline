//! Heartbeat einer Service-Instanz (Design-Doc 4.4, 9).
//!
//! [`ServiceState`] hält den veränderlichen Zustand (Phase, Pause, Degradierung, aktive Jobs,
//! Fähigkeiten). [`build_heartbeat`] ist eine reine Funktion darüber und damit gut testbar;
//! der Sendetask lebt in [`crate::runtime`].

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{Notify, watch};

use crate::generated::{
    ServiceHeartbeatV1, ServiceHeartbeatV1Capabilities, ServiceHeartbeatV1Host,
    ServiceHeartbeatV1Instance, ServiceHeartbeatV1Load, ServiceHeartbeatV1Status,
    ServiceHeartbeatV1Version,
};
use crate::runtime::ServiceInfo;

const PHASE_STARTING: u8 = 0;
const PHASE_RUNNING: u8 = 1;
const PHASE_STOPPING: u8 = 2;

/// Geteilter Zustand einer Instanz; wird von Heartbeat, Pause-Handlern und Service-Code gelesen
/// bzw. geschrieben.
#[derive(Debug)]
pub struct ServiceState {
    phase: AtomicU8,
    paused: watch::Sender<bool>,
    degraded: Mutex<Option<String>>,
    capabilities: Mutex<Option<ServiceHeartbeatV1Capabilities>>,
    active_jobs: AtomicU64,
    /// Weckt den Heartbeat-Task für eine sofortige Sendung (Pause/Resume, Statuswechsel).
    pub(crate) wake: Notify,
}

impl Default for ServiceState {
    fn default() -> Self {
        Self {
            phase: AtomicU8::new(PHASE_STARTING),
            paused: watch::channel(false).0,
            degraded: Mutex::new(None),
            capabilities: Mutex::new(None),
            active_jobs: AtomicU64::new(0),
            wake: Notify::new(),
        }
    }
}

impl ServiceState {
    pub fn set_running(&self) {
        self.phase.store(PHASE_RUNNING, Ordering::SeqCst);
        self.wake.notify_one();
    }

    pub fn set_stopping(&self) {
        self.phase.store(PHASE_STOPPING, Ordering::SeqCst);
    }

    pub fn is_stopping(&self) -> bool {
        self.phase.load(Ordering::SeqCst) == PHASE_STOPPING
    }

    /// Setzt die Pause und weckt den Heartbeat; `true`, wenn sich der Wert geändert hat.
    pub fn set_paused(&self, paused: bool) -> bool {
        let changed = self.paused.send_if_modified(|p| {
            let changed = *p != paused;
            *p = paused;
            changed
        });
        self.wake.notify_one();
        changed
    }

    pub fn is_paused(&self) -> bool {
        *self.paused.borrow()
    }

    pub(crate) fn subscribe_paused(&self) -> watch::Receiver<bool> {
        self.paused.subscribe()
    }

    /// `Some(grund)` markiert die Instanz als `degraded`, `None` hebt es auf.
    pub fn set_degraded(&self, reason: Option<String>) {
        let mut guard = self.degraded.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != reason {
            *guard = reason;
            drop(guard);
            self.wake.notify_one();
        }
    }

    pub fn degraded(&self) -> Option<String> {
        self.degraded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_capabilities(&self, caps: ServiceHeartbeatV1Capabilities) {
        *self.capabilities.lock().unwrap_or_else(|e| e.into_inner()) = Some(caps);
        self.wake.notify_one();
    }

    pub fn capabilities(&self) -> Option<ServiceHeartbeatV1Capabilities> {
        self.capabilities
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn active_jobs(&self) -> u64 {
        self.active_jobs.load(Ordering::SeqCst)
    }

    pub(crate) fn job_started(&self) {
        self.active_jobs.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn job_finished(&self) {
        // Nie unter 0 fallen, auch bei Fehlbedienung.
        let mut cur = self.active_jobs.load(Ordering::SeqCst);
        while cur > 0 {
            match self.active_jobs.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Statuspriorität: `Stopping` > `Starting` > `Paused` > `Degraded` > `Running`.
    pub fn status(&self) -> ServiceHeartbeatV1Status {
        match self.phase.load(Ordering::SeqCst) {
            PHASE_STOPPING => ServiceHeartbeatV1Status::Stopping,
            PHASE_STARTING => ServiceHeartbeatV1Status::Starting,
            _ if self.is_paused() => ServiceHeartbeatV1Status::Paused,
            _ if self.degraded().is_some() => ServiceHeartbeatV1Status::Degraded,
            _ => ServiceHeartbeatV1Status::Running,
        }
    }
}

/// Bauen des Heartbeats aus dem aktuellen Zustand.
pub fn build_heartbeat(
    info: &ServiceInfo,
    instance: &str,
    host: &str,
    started_at: DateTime<Utc>,
    interval: Duration,
    state: &ServiceState,
) -> ServiceHeartbeatV1 {
    let status = state.status();
    let status_detail = if status == ServiceHeartbeatV1Status::Degraded {
        state.degraded()
    } else {
        None
    };
    ServiceHeartbeatV1 {
        capabilities: state.capabilities(),
        commit: info.heartbeat_commit(),
        host: ServiceHeartbeatV1Host::try_from(host).expect("host is non-empty"),
        instance: ServiceHeartbeatV1Instance::try_from(instance).expect("instance is non-empty"),
        interval_s: Some(interval.as_secs_f64()),
        load: Some(ServiceHeartbeatV1Load {
            active_jobs: Some(state.active_jobs()),
            cpu_percent: None,
            memory_bytes: resident_memory_bytes(),
        }),
        service: info.service,
        started_at: Some(started_at),
        status,
        status_detail,
        version: ServiceHeartbeatV1Version::try_from(info.version).expect("version is non-empty"),
    }
}

/// Resident Set Size des Prozesses (Linux: `/proc/self/status`, sonst `None`).
fn resident_memory_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    Some(kb * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::ServiceName;
    use crate::nats::StreamSetup;
    use std::path::Path;

    fn info() -> ServiceInfo {
        ServiceInfo {
            service: ServiceName::Encoder,
            version: "0.1.0",
            commit: "0123456789ab",
            stream_setup: StreamSetup::CreateOnly,
        }
    }

    fn hb(state: &ServiceState) -> ServiceHeartbeatV1 {
        build_heartbeat(
            &info(),
            "encoder@macmini",
            "macmini",
            Utc::now(),
            Duration::from_secs(10),
            state,
        )
    }

    #[test]
    fn status_priority() {
        let s = ServiceState::default();
        assert_eq!(hb(&s).status, ServiceHeartbeatV1Status::Starting);
        s.set_running();
        assert_eq!(hb(&s).status, ServiceHeartbeatV1Status::Running);
        s.set_degraded(Some("Freigabe weg".into()));
        assert_eq!(hb(&s).status, ServiceHeartbeatV1Status::Degraded);
        s.set_paused(true);
        assert_eq!(hb(&s).status, ServiceHeartbeatV1Status::Paused);
        s.set_stopping();
        assert_eq!(hb(&s).status, ServiceHeartbeatV1Status::Stopping);
        s.set_paused(false);
        assert_eq!(hb(&s).status, ServiceHeartbeatV1Status::Stopping);
    }

    #[test]
    fn invalid_commit_is_omitted() {
        let mut bad = info();
        bad.commit = "not-a-sha";
        let s = ServiceState::default();
        let hb = build_heartbeat(&bad, "i", "h", Utc::now(), Duration::from_secs(10), &s);
        assert!(hb.commit.is_none());
        assert!(serde_json::to_value(hb).unwrap().get("commit").is_none());
    }

    #[test]
    fn detail_only_when_degraded() {
        let s = ServiceState::default();
        s.set_running();
        s.set_degraded(Some("Freigabe weg".into()));
        assert_eq!(hb(&s).status_detail.as_deref(), Some("Freigabe weg"));
        s.set_paused(true);
        assert_eq!(hb(&s).status_detail, None, "paused überdeckt degraded");
        s.set_paused(false);
        s.set_degraded(None);
        assert_eq!(hb(&s).status_detail, None);
    }

    #[test]
    fn active_jobs_counted_by_guards() {
        let s = std::sync::Arc::new(ServiceState::default());
        let a = crate::runtime::ActiveJobGuard::new(s.clone());
        let b = crate::runtime::ActiveJobGuard::new(s.clone());
        assert_eq!(hb(&s).load.unwrap().active_jobs, Some(2));
        drop(a);
        assert_eq!(hb(&s).load.unwrap().active_jobs, Some(1));
        drop(b);
        assert_eq!(hb(&s).load.unwrap().active_jobs, Some(0));
    }

    #[test]
    fn heartbeat_validates_against_schema() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
        let read = |rel: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(root.join(rel)).unwrap()).unwrap()
        };
        let base = "https://schemas.video-pipeline.invalid/";
        let mut registry = jsonschema::Registry::new();
        for rel in [
            "defs/service-name.schema.json",
            "defs/encode-profile.schema.json",
        ] {
            registry = registry.add(format!("{base}{rel}"), read(rel)).unwrap();
        }
        let registry = registry.prepare().unwrap();
        let mut schema = read("events/service.heartbeat.v1.schema.json");
        schema["$id"] = format!("{base}events/service.heartbeat.v1.schema.json").into();
        let validator = jsonschema::options()
            .with_registry(&registry)
            .build(&schema)
            .unwrap();

        let s = ServiceState::default();
        s.set_running();
        s.set_capabilities(ServiceHeartbeatV1Capabilities {
            platform: Some("linux/amd64".into()),
            ..Default::default()
        });
        let value = serde_json::to_value(hb(&s)).unwrap();
        assert_eq!(value["commit"], "0123456789ab");
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:#?}\n{value:#}");
    }
}
