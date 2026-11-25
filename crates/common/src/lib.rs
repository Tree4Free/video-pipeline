//! Gemeinsame Bausteine aller Rust-Services.
//!
//! Geplante Module (siehe Issues mit Label `area:common`):
//! - `generated`: Rust-Typen und Subject↔Payload-Registry, erzeugt aus `/schemas` mit
//!   `tools/codegen.sh` (`Envelope`, `*Config`, Payloads; Trait [`message::Message`])
//! - `envelope`: Event-Umschlag nach Design-Doc 4.2 (Logik; Typen siehe `generated`)
//! - `nats`: Verbindung, JetStream-Streams, Umschlag, Publisher, idempotente Consumer (fertig)
//! - `config`: typisierte Konfiguration und Beobachtung des KV-Buckets `vp-config`
//! - `paths`: Abbildung logischer Pfade auf `storage_root`
//! - `telemetry`: `tracing`-Initialisierung
//! - `heartbeat`, Pause/Resume, Laufzeit/Shutdown: siehe #84

pub mod config;
pub mod generated;
pub mod message;
pub mod nats;
pub mod paths;
pub mod probe;
pub mod telemetry;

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
