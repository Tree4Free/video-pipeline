//! Zuordnung Subject ↔ Payload-Typ (Design-Doc 4.3).
//!
//! Der Trait [`Message`] und die Tabelle [`CatalogEntry`] werden für jeden Eintrag aus
//! `schemas/catalog.json` in [`crate::generated`] implementiert bzw. gefüllt.

/// `requested_by` of commands the catalog watchdog sends on its own (`job.retry` for orphaned
/// encodes). Shared by the catalog (sender) and the analyzer (retry budget).
pub const WATCHDOG_REQUESTER: &str = "watchdog";

/// Art einer Nachricht.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    Event,
    Command,
}

/// Ein Eintrag des Event-Katalogs (`schemas/catalog.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogEntry {
    /// NATS-Subject ohne Profil-Suffix, z. B. `vp.encode.requested`.
    pub subject: &'static str,
    /// Event-Typ, z. B. `encode.requested`.
    pub r#type: &'static str,
    pub version: u32,
    pub kind: MessageKind,
    /// JetStream-Stream; `None` = Core-NATS ohne Persistenz.
    pub stream: Option<&'static str>,
    pub persistent: bool,
    /// Schemapfad relativ zu `schemas/`.
    pub schema: &'static str,
    /// Beispielpfad relativ zu `schemas/`.
    pub example: &'static str,
}

/// Payload eines Events oder Commands; die Implementierung wird generiert.
pub trait Message: serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static {
    const TYPE: &'static str;
    const VERSION: u32;
    const SUBJECT: &'static str;
    const KIND: MessageKind;
    const STREAM: Option<&'static str>;
}

/// Ein Eintrag der Request/Reply-Abfragen (`schemas/catalog.json`, Schlüssel `queries`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryEntry {
    /// NATS-Subject, z. B. `vp.catalog.video.get`.
    pub subject: &'static str,
    /// Name der Abfrage, z. B. `catalog.video.get`.
    pub name: &'static str,
    pub version: u32,
    /// Schemapfad des Requests relativ zu `schemas/`.
    pub request_schema: &'static str,
    /// Schemapfad der Response relativ zu `schemas/`.
    pub response_schema: &'static str,
}

/// Request-Body einer Core-NATS-Abfrage (ohne Umschlag). Fehler kommen über die Header
/// `Nats-Service-Error` / `Nats-Service-Error-Code`, nicht im Body. Die Implementierung wird generiert.
pub trait Query: serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static {
    const SUBJECT: &'static str;
    type Response: serde::Serialize + serde::de::DeserializeOwned + Send + Sync + 'static;
}
