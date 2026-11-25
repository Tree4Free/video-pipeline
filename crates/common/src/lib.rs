//! Gemeinsame Bausteine aller Rust-Services.
//!
//! Geplante Module (siehe Issues mit Label `area:common`):
//! - `envelope`: Event-Umschlag nach Design-Doc 4.2 (generierte Typen aus `/schemas`)
//! - `nats`: Verbindung, JetStream-Streams, Work-Queues, idempotente Handler
//! - `config`: Beobachtung des KV-Buckets `vp-config`
//! - `heartbeat`: `vp.service.heartbeat`
//! - `paths`: Abbildung logischer Pfade auf `storage_root`
//! - `telemetry`: `tracing`-Initialisierung

pub mod probe;

/// Platzhalter bis die echten Module existieren. Wird von den Service-Stubs aufgerufen,
/// damit der Workspace von Anfang an baut. Entfernen, sobald `telemetry` existiert.
pub fn init_placeholder(service: &str) {
    println!("vp-{service}: noch nicht implementiert");
}

#[cfg(test)]
mod tests {
    #[test]
    fn workspace_builds() {
        super::init_placeholder("test");
    }
}
