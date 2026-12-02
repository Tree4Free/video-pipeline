//! Gemeinsame Bausteine aller Rust-Services.
//!
//! Geplante Module (siehe Issues mit Label `area:common`):
//! - `generated`: Rust-Typen und Subject↔Payload-Registry, erzeugt aus `/schemas` mit
//!   `tools/codegen.sh` (`Envelope`, `*Config`, Payloads; Trait [`message::Message`])
//! - `envelope`: Event-Umschlag nach Design-Doc 4.2 (Logik; Typen siehe `generated`)
//! - `nats`: Verbindung, JetStream-Streams, Umschlag, Publisher, idempotente Consumer (fertig)
//! - `config`: typisierte Konfiguration und Beobachtung des KV-Buckets `vp-config`
//! - `naming`: gemeinsame Namensfaltung (`fold`, `MatchConfig`) und Buchstabengruppe (`letter_group`)
//! - `paths`: Abbildung logischer Pfade auf `storage_root`
//! - `telemetry`: `tracing`-Initialisierung
//! - `runtime`: gemeinsamer Start der Services (CLI/Env, NATS, Streams, Signale, Shutdown)
//! - `heartbeat`: Heartbeat-Zustand und `build_heartbeat`
//! - `parent`: optional Überwachung des Elternprozesses (`VP_EXIT_WITH_PARENT`)
//! - `pause`: Pause/Resume per Command, `PauseGate`
//! - `status_pipe`: Spiegelung veröffentlichter Events in eine FIFO (`VP_STATUS_PIPE`)

pub mod config;
pub mod generated;
pub mod heartbeat;
pub mod message;
pub mod naming;
pub mod nats;
pub mod parent;
pub mod paths;
pub mod pause;
pub mod probe;
pub mod runtime;
pub mod status_pipe;
pub mod telemetry;

pub use message::WATCHDOG_REQUESTER;
