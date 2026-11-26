//! Live-Fortschritt laufender Encodes (nicht persistent).
//!
//! Das Dashboard liest ihn über [`ProgressSource`]; die echte Quelle (`vp.encode.progress`)
//! ist [`crate::live::progress::LiveProgress`]. [`NoProgress`] gilt ohne NATS.

use serde::Serialize;

/// Stand eines laufenden Encodes (`EncodeProgress` der OpenAPI).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EncodeProgress {
    pub video_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_name: Option<String>,
    pub profile: String,
    pub instance: String,
    pub percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    pub eta_s: Option<f64>,
    pub started_at: String,
}

pub trait ProgressSource: Send + Sync {
    /// Aktuell laufende Encodes.
    fn active(&self) -> Vec<EncodeProgress>;
}

/// Liefert nie laufende Encodes.
#[derive(Debug, Default)]
pub struct NoProgress;

impl ProgressSource for NoProgress {
    fn active(&self) -> Vec<EncodeProgress> {
        Vec::new()
    }
}
