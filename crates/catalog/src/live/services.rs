//! Service-Instanzen aus `vp.service.heartbeat` (Design-Doc 4.4, 9).

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use tokio::sync::broadcast;
use vp_common::generated::{ServiceHeartbeatV1, ServiceHeartbeatV1Status};
use vp_common::runtime::is_pausable;

use super::Clock;

/// Heartbeat-Abstand, wenn die Instanz keinen meldet (entspricht dem Vorgabewert der Laufzeit).
pub const DEFAULT_INTERVAL_S: f64 = 10.0;
/// Vorgabe für das Vielfache des Intervalls, nach dem eine Instanz als `offline` gilt.
pub const DEFAULT_OFFLINE_FACTOR: f64 = 3.0;

/// `ServiceInstance.status` der OpenAPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InstanceStatus {
    Online,
    Degraded,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Load {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_jobs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_jobs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_bytes: Option<u64>,
}

/// `Capabilities` der OpenAPI (Teilmenge der Heartbeat-Fähigkeiten).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Capabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hwaccel: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_jobs: Option<u64>,
}

/// `ServiceInstance` der OpenAPI.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceInstance {
    pub instance: String,
    pub service: String,
    pub host: String,
    pub version: String,
    /// Build commit of the instance (#367); absent for senders that do not report it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub status: InstanceStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    pub paused: bool,
    /// `false` for services without pause/resume consumers (catalog, #254).
    pub pausable: bool,
    pub last_heartbeat_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load: Option<Load>,
}

/// Änderung für Abonnenten (WebSocket, #116).
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceChange {
    Updated(Box<ServiceInstance>),
    /// Die Instanz hat zu lange keinen Heartbeat gesendet (einmal je Übergang).
    WentOffline(String),
}

struct Entry {
    heartbeat: ServiceHeartbeatV1,
    received_at: SystemTime,
    offline_notified: bool,
}

pub struct ServiceRegistry {
    entries: RwLock<HashMap<String, Entry>>,
    clock: Clock,
    offline_factor: f64,
    tx: broadcast::Sender<ServiceChange>,
}

fn rfc3339(t: SystemTime) -> String {
    DateTime::<Utc>::from(t).to_rfc3339_opts(SecondsFormat::Millis, true)
}

impl ServiceRegistry {
    pub fn new(clock: Clock, offline_factor: f64) -> Self {
        Self {
            entries: RwLock::default(),
            clock,
            offline_factor,
            tx: broadcast::channel(256).0,
        }
    }

    fn is_offline(&self, e: &Entry, now: SystemTime) -> bool {
        let interval = e
            .heartbeat
            .interval_s
            .filter(|i| i.is_finite() && *i > 0.0)
            .unwrap_or(DEFAULT_INTERVAL_S);
        let limit = Duration::from_secs_f64((interval * self.offline_factor).min(1e9));
        now.duration_since(e.received_at)
            .is_ok_and(|age| age > limit)
    }

    fn view(&self, instance: &str, e: &Entry, now: SystemTime) -> ServiceInstance {
        let hb = &e.heartbeat;
        let status = if self.is_offline(e, now) {
            InstanceStatus::Offline
        } else if hb.status == ServiceHeartbeatV1Status::Degraded {
            InstanceStatus::Degraded
        } else {
            InstanceStatus::Online
        };
        let max_jobs = hb
            .capabilities
            .as_ref()
            .and_then(|c| c.parallel_jobs)
            .map(|n| n.get());
        let load = hb.load.as_ref().map(|l| Load {
            active_jobs: l.active_jobs,
            max_jobs,
            cpu_percent: l.cpu_percent,
            mem_bytes: l.memory_bytes,
        });
        let capabilities = hb.capabilities.as_ref().map(|c| Capabilities {
            platform: c.platform.clone(),
            profiles: c.encode_profiles.iter().map(|p| p.to_string()).collect(),
            hwaccel: c.hwaccel.clone(),
            parallel_jobs: c.parallel_jobs.map(|n| n.get()),
        });
        ServiceInstance {
            instance: instance.to_owned(),
            service: hb.service.to_string(),
            host: hb.host.to_string(),
            version: hb.version.to_string(),
            commit: hb.commit.as_ref().map(|c| c.to_string()),
            status,
            status_detail: hb.status_detail.clone(),
            paused: hb.status == ServiceHeartbeatV1Status::Paused,
            pausable: is_pausable(hb.service),
            last_heartbeat_at: rfc3339(e.received_at),
            started_at: hb
                .started_at
                .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true)),
            capabilities,
            load,
        }
    }

    /// Speichert den letzten Heartbeat der Instanz `instance` (`<service>@<host>`).
    pub fn record(&self, instance: &str, hb: ServiceHeartbeatV1, received_at: SystemTime) {
        let entry = Entry {
            heartbeat: hb,
            received_at,
            offline_notified: false,
        };
        let view = self.view(instance, &entry, (self.clock)());
        self.entries
            .write()
            .expect("registry lock")
            .insert(instance.to_owned(), entry);
        let _ = self.tx.send(ServiceChange::Updated(Box::new(view)));
    }

    /// Alle Instanzen, nach Kennung sortiert.
    pub fn list(&self) -> Vec<ServiceInstance> {
        let now = (self.clock)();
        let guard = self.entries.read().expect("registry lock");
        let mut out: Vec<_> = guard.iter().map(|(k, e)| self.view(k, e, now)).collect();
        out.sort_by(|a, b| a.instance.cmp(&b.instance));
        out
    }

    pub fn get(&self, instance: &str) -> Option<ServiceInstance> {
        let now = (self.clock)();
        let guard = self.entries.read().expect("registry lock");
        guard.get(instance).map(|e| self.view(instance, e, now))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServiceChange> {
        self.tx.subscribe()
    }

    /// Meldet Instanzen, die gerade offline gegangen sind (je Übergang genau einmal).
    pub fn sweep(&self) {
        let now = (self.clock)();
        let mut guard = self.entries.write().expect("registry lock");
        for (instance, e) in guard.iter_mut() {
            if !e.offline_notified && self.is_offline(e, now) {
                e.offline_notified = true;
                let _ = self.tx.send(ServiceChange::WentOffline(instance.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use vp_common::generated::{
        ServiceHeartbeatV1Capabilities, ServiceHeartbeatV1Load, ServiceName,
    };

    fn clock() -> (Clock, Arc<AtomicU64>) {
        let secs = Arc::new(AtomicU64::new(1_800_000_000));
        let s = secs.clone();
        let c: Clock = Arc::new(move || {
            SystemTime::UNIX_EPOCH + Duration::from_secs(s.load(Ordering::SeqCst))
        });
        (c, secs)
    }

    fn hb(status: ServiceHeartbeatV1Status) -> ServiceHeartbeatV1 {
        ServiceHeartbeatV1 {
            capabilities: Some(ServiceHeartbeatV1Capabilities {
                platform: Some("linux/amd64".into()),
                parallel_jobs: std::num::NonZeroU64::new(2),
                ..Default::default()
            }),
            commit: Some("0123456789ab".try_into().unwrap()),
            host: "nas".try_into().unwrap(),
            instance: "encoder-nas".try_into().unwrap(),
            interval_s: Some(10.0),
            load: Some(ServiceHeartbeatV1Load {
                active_jobs: Some(1),
                cpu_percent: Some(40.5),
                memory_bytes: Some(1024),
            }),
            service: ServiceName::Encoder,
            started_at: None,
            status,
            status_detail: None,
            version: "0.1.0".try_into().unwrap(),
        }
    }

    fn setup() -> (ServiceRegistry, Arc<AtomicU64>) {
        let (c, secs) = clock();
        (ServiceRegistry::new(c, 3.0), secs)
    }

    fn rec(r: &ServiceRegistry, status: ServiceHeartbeatV1Status) {
        r.record("encoder@nas", hb(status), (r.clock)());
    }

    #[test]
    fn running_is_online_with_mapped_load() {
        let (r, _) = setup();
        rec(&r, ServiceHeartbeatV1Status::Running);
        let s = r.get("encoder@nas").unwrap();
        assert_eq!(s.status, InstanceStatus::Online);
        assert!(!s.paused);
        let load = s.load.unwrap();
        assert_eq!(load.active_jobs, Some(1));
        assert_eq!(load.max_jobs, Some(2));
        assert_eq!(load.mem_bytes, Some(1024));
        assert_eq!(s.service, "encoder");
        assert!(r.get("encoder@other").is_none());
    }

    #[test]
    fn view_takes_commit_from_heartbeat() {
        let (r, _) = setup();
        rec(&r, ServiceHeartbeatV1Status::Running);
        assert_eq!(
            r.get("encoder@nas").unwrap().commit.as_deref(),
            Some("0123456789ab")
        );
        let mut old = hb(ServiceHeartbeatV1Status::Running);
        old.commit = None;
        r.record("encoder@old", old, (r.clock)());
        let v = r.get("encoder@old").unwrap();
        assert_eq!(v.commit, None);
        assert!(serde_json::to_value(&v).unwrap().get("commit").is_none());
    }

    #[test]
    fn view_sets_pausable_from_service() {
        let (r, _) = setup();
        rec(&r, ServiceHeartbeatV1Status::Running);
        let mut c = hb(ServiceHeartbeatV1Status::Running);
        c.service = ServiceName::Catalog;
        r.record("catalog@nas", c, (r.clock)());
        assert!(r.get("encoder@nas").unwrap().pausable);
        assert!(!r.get("catalog@nas").unwrap().pausable);
    }

    #[test]
    fn paused_is_online_and_paused() {
        let (r, _) = setup();
        rec(&r, ServiceHeartbeatV1Status::Paused);
        let s = r.get("encoder@nas").unwrap();
        assert_eq!(s.status, InstanceStatus::Online);
        assert!(s.paused);
    }

    #[test]
    fn degraded_is_degraded() {
        let (r, _) = setup();
        rec(&r, ServiceHeartbeatV1Status::Degraded);
        assert_eq!(
            r.get("encoder@nas").unwrap().status,
            InstanceStatus::Degraded
        );
    }

    #[test]
    fn offline_after_factor_times_interval_and_back_online() {
        let (r, secs) = setup();
        let mut rx = r.subscribe();
        rec(&r, ServiceHeartbeatV1Status::Running);
        assert!(matches!(rx.try_recv(), Ok(ServiceChange::Updated(_))));
        secs.fetch_add(30, Ordering::SeqCst); // genau 3 × 10 s: noch online
        r.sweep();
        assert_eq!(r.get("encoder@nas").unwrap().status, InstanceStatus::Online);
        assert!(rx.try_recv().is_err());
        secs.fetch_add(1, Ordering::SeqCst);
        assert_eq!(r.list()[0].status, InstanceStatus::Offline);
        r.sweep();
        r.sweep(); // genau einmal je Übergang
        assert_eq!(
            rx.try_recv().unwrap(),
            ServiceChange::WentOffline("encoder@nas".into())
        );
        assert!(rx.try_recv().is_err());
        rec(&r, ServiceHeartbeatV1Status::Running);
        assert_eq!(r.get("encoder@nas").unwrap().status, InstanceStatus::Online);
        secs.fetch_add(100, Ordering::SeqCst);
        r.sweep();
        assert!(matches!(rx.try_recv(), Ok(ServiceChange::Updated(_))));
        assert!(matches!(rx.try_recv(), Ok(ServiceChange::WentOffline(_))));
    }

    #[test]
    fn missing_interval_uses_default() {
        let (r, secs) = setup();
        let mut h = hb(ServiceHeartbeatV1Status::Running);
        h.interval_s = None;
        r.record("encoder@nas", h, (r.clock)());
        secs.fetch_add(31, Ordering::SeqCst);
        assert_eq!(
            r.get("encoder@nas").unwrap().status,
            InstanceStatus::Offline
        );
    }

    #[test]
    fn list_is_sorted() {
        let (r, _) = setup();
        r.record(
            "sorter@b",
            hb(ServiceHeartbeatV1Status::Running),
            (r.clock)(),
        );
        r.record(
            "analyzer@a",
            hb(ServiceHeartbeatV1Status::Running),
            (r.clock)(),
        );
        let names: Vec<_> = r.list().into_iter().map(|s| s.instance).collect();
        assert_eq!(names, ["analyzer@a", "sorter@b"]);
    }
}
