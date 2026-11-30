//! NATS/JetStream-Anbindung aller Services (Design-Doc 4.1–4.3).
//!
//! - [`connect`]: Verbindungsaufbau aus `VP_NATS_*`-Umgebungsvariablen
//! - [`streams`]: idempotentes Anlegen der Streams `VP_EVENTS`, `VP_HASH`, `VP_ENCODE`
//! - [`envelope`] / [`publish`]: Umschlag bauen und typisiert veröffentlichen
//! - [`decode`]: Umschlag + Payload prüfen, vorherige Schema-Version hochziehen
//! - [`broadcast`]: Core-Abos für Nachrichten an jede Instanz (Pause/Resume, Job-Commands, Künstler)
//! - [`consumer`]: Consumer-Namenskonvention und Verarbeitungsschleife mit Ack/Nak/Backoff
//! - [`processed`]: Schutz vor doppelter Verarbeitung (erste Verteidigungslinie)
//! - [`query`]: typisierter Request/Reply-Client für Catalog-Abfragen (mit Attrappe für Tests)

pub mod broadcast;
pub mod connect;
pub mod consumer;
pub mod decode;
pub mod envelope;
pub mod processed;
pub mod publish;
pub mod query;
pub mod streams;

pub use broadcast::{BroadcastSubscription, subscribe_broadcast};
pub use connect::{NatsConfig, connect, is_connected, wait_connected};
pub use consumer::{
    ConsumerSpec, Delivery, HandlerError, consumer_name, get_or_create_consumer, run_consumer,
    run_consumer_gated, run_consumer_with,
};
pub use decode::{DecodeError, Incoming, Upgrade, decode, decode_with_previous};
pub use envelope::{EventContext, Source, build_envelope};
pub use processed::{MemoryProcessedStore, ProcessedStore};
pub use publish::Publisher;
pub use query::{
    DEFAULT_QUERY_TIMEOUT, ERROR_CODE_HEADER, ERROR_HEADER, MockQueryClient, NatsQueryClient,
    QueryClient, QueryError, decode_reply,
};
pub use streams::{StreamSetup, ensure_streams, stream_configs, stream_for_subject};

/// Fehler der NATS-Schicht.
#[derive(Debug, thiserror::Error)]
pub enum NatsError {
    #[error("ungültige NATS-Konfiguration: {0}")]
    Config(String),
    #[error("NATS-Verbindung fehlgeschlagen: {0}")]
    Connect(String),
    #[error("JetStream: {0}")]
    JetStream(String),
    #[error("Veröffentlichen fehlgeschlagen: {0}")]
    Publish(String),
    #[error("Serialisierung: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("Stream {stream} weicht von der Referenz ab: {detail}")]
    StreamMismatch { stream: String, detail: String },
    #[error("Nachricht zu groß: {size} Bytes (Limit {max})")]
    TooLarge { size: usize, max: usize },
    #[error("Speicher für verarbeitete Events: {0}")]
    Store(String),
}

pub(crate) fn js_err(e: impl std::fmt::Display) -> NatsError {
    NatsError::JetStream(e.to_string())
}
