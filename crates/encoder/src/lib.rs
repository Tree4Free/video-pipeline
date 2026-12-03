//! vp-encoder: Encoding nach Profil (AV1/H.265), Dekodier-Prüfung.
//!
//! - [`config`] – Encoder-Konfiguration aus dem Schema, [`config::Backend`], [`config::ToolPaths`]
//! - [`probe_ext`] – Hilfen über dem gemeinsamen `vp_common::probe::ProbeInfo`
//! - [`plan()`] – reine Planung → [`EncodePlan`] (Prozesse, Mapping, Warnungen)
//! - [`backend`] – `svtav1-essential`, `ffmpeg`, `remux`
//! - [`mapping`] – MP4-Regeln (6.5)
//! - [`runner`] – Ausführung mit Pipes, Fortschritt, Abbruch
//! - [`source`] – Encode-Quelle: Bibliotheksdatei, ggf. über den Catalog aufgelöst
//! - [`verify`] – Verifikation der Ergebnisdatei (6.6)
//! - [`job`] – Job-Ablauf ohne NATS: Planen → Encoding → Verifikation → `staging/`
//! - [`service`] – NATS-Anbindung: Work-Queue je Profil, Speicher-Check, Heartbeat, Commands
//! - [`bench`] – `vp-encoder bench`: Benchmark für Profile, Speed-Stufen und `parallel_jobs`
//! - [`capabilities`] – Welche Werkzeuge/Encoder gibt es auf dieser Maschine?

pub mod backend;
pub mod bench;
pub mod capabilities;
pub mod config;
pub mod devfaults;
pub(crate) mod durable;
pub mod job;
pub(crate) mod lease;
pub mod mapping;
pub mod plan;
pub mod probe_ext;
pub mod progress;
pub mod runner;
pub mod service;
pub mod source;
pub mod supersede;
pub mod svt_color;
pub mod verify;

pub use plan::{EncodePlan, PlanError, PlanIo, PlanMode, PlanWarning, plan};
