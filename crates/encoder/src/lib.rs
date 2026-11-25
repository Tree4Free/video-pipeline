//! vp-encoder: Encoding nach Profil (AV1/H.265), Dekodier-Prüfung.
//!
//! - [`profile`] – Profile und Encoder-Einstellungen (Design-Doc 6.4)
//! - [`probe`] – Probe-Daten der Quelle (Eingabe der Planung)
//! - [`plan()`] – reine Planung → [`EncodePlan`] (Prozesse, Mapping, Warnungen)
//! - [`backend`] – `svtav1-essential`, `ffmpeg`, `remux`
//! - [`mapping`] – MP4-Regeln (6.5)
//! - [`runner`] – Ausführung mit Pipes, Fortschritt, Abbruch
//! - [`verify`] – Verifikation der Ergebnisdatei (6.6)
//! - [`capabilities`] – Welche Werkzeuge/Encoder gibt es auf dieser Maschine?

pub mod backend;
pub mod capabilities;
pub mod mapping;
pub mod plan;
pub mod probe;
pub mod profile;
pub mod progress;
pub mod runner;
pub mod verify;

pub use plan::{EncodePlan, PlanError, PlanIo, PlanMode, PlanWarning, plan};
