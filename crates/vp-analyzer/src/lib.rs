//! Analyzer: from the inbox to a hashed video, and the duplicate decisions.
//!
//! - [`inbox`]: polling scan with a stability period, empty-folder cleanup.
//! - [`service`]: ingest, the probe job (ffprobe, SHA-256, rejects) and the duplicate step.
//! - [`decisions`]: what happens when a duplicate is resolved in the UI.
//! - [`quality`]: quality comparison of a duplicate with the existing video.
//! - [`settings`]: analyzer settings stored in the catalog.

pub mod decisions;
pub mod inbox;
pub mod quality;
pub mod service;
pub mod settings;

pub use service::Analyzer;
