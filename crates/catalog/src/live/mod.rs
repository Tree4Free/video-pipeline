//! Live-Daten aus Core-NATS, nicht persistent (Design-Doc 4.3, 9): Service-Heartbeats und
//! Encode-Fortschritt. Die Quellen halten ihren Stand im Speicher und stellen ihn für die
//! REST-Endpunkte und (später) den WebSocket bereit.

pub mod events;
pub mod progress;
pub mod services;
pub mod subscriber;

use std::sync::Arc;
use std::time::SystemTime;

/// Injizierbare Uhr (Tests).
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// Systemuhr.
pub fn system_clock() -> Clock {
    Arc::new(SystemTime::now)
}

/// Intervall, in dem `sweep` aufgerufen wird.
pub const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
