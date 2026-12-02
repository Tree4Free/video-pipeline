//! Typisiertes Veröffentlichen.

use async_nats::{Client, HeaderMap, jetstream};

use super::NatsError;
use super::envelope::{EventContext, Source, build_envelope};
use crate::generated::Envelope;
use crate::message::Message;
use crate::status_pipe::StatusMirror;

/// Veröffentlicht Events/Commands mit Umschlag. Persistente Nachrichten gehen per JetStream
/// (mit `Nats-Msg-Id` = Event-ID, Bestätigung abgewartet), alle anderen per Core-NATS.
#[derive(Clone)]
pub struct Publisher {
    client: Client,
    js: jetstream::Context,
    source: Source,
    status: Option<StatusMirror>,
}

impl Publisher {
    pub fn new(client: Client, source: Source) -> Self {
        let js = jetstream::new(client.clone());
        Self {
            client,
            js,
            source,
            status: None,
        }
    }

    /// Mirrors every successfully published event to the status pipe (`VP_STATUS_PIPE`, #303).
    #[must_use]
    pub fn with_status_mirror(mut self, mirror: Option<StatusMirror>) -> Self {
        self.status = mirror;
        self
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn jetstream(&self) -> &jetstream::Context {
        &self.js
    }

    pub async fn publish<M: Message>(
        &self,
        payload: &M,
        ctx: &EventContext,
    ) -> Result<Envelope, NatsError> {
        self.send(M::SUBJECT.to_string(), payload, ctx).await
    }

    /// Mit Subject-Suffix, z. B. `encode.requested.<profil>`.
    pub async fn publish_to<M: Message>(
        &self,
        subject_suffix: &str,
        payload: &M,
        ctx: &EventContext,
    ) -> Result<Envelope, NatsError> {
        self.send(format!("{}.{subject_suffix}", M::SUBJECT), payload, ctx)
            .await
    }

    /// Sendet einen fertigen Umschlag erneut (gleiche Event-ID, daher innerhalb des
    /// Deduplizierungsfensters wirkungslos). Gedacht für Wiederholungen nach Fehlern.
    pub async fn republish<M: Message>(&self, envelope: &Envelope) -> Result<(), NatsError> {
        self.send_envelope::<M>(M::SUBJECT.to_string(), envelope)
            .await
    }

    /// Wie [`Self::republish`], aber mit Subject-Suffix (Gegenstück zu [`Self::publish_to`]),
    /// z. B. `encode.requested.<profil>`.
    pub async fn republish_to<M: Message>(
        &self,
        subject_suffix: &str,
        envelope: &Envelope,
    ) -> Result<(), NatsError> {
        self.send_envelope::<M>(format!("{}.{subject_suffix}", M::SUBJECT), envelope)
            .await
    }

    async fn send_envelope<M: Message>(
        &self,
        subject: String,
        envelope: &Envelope,
    ) -> Result<(), NatsError> {
        let bytes = serde_json::to_vec(envelope)?;
        let max = self.client.server_info().max_payload;
        if max > 0 && bytes.len() > max {
            return Err(NatsError::TooLarge {
                size: bytes.len(),
                max,
            });
        }
        let mirror_subject = self.status.is_some().then(|| subject.clone());
        if M::STREAM.is_some() {
            let mut headers = HeaderMap::new();
            headers.insert("Nats-Msg-Id", envelope.id.as_str());
            self.js
                .publish_with_headers(subject, headers, bytes.into())
                .await
                .map_err(|e| NatsError::Publish(e.to_string()))?
                .await
                .map_err(|e| NatsError::Publish(e.to_string()))?;
        } else {
            self.client
                .publish(subject, bytes.into())
                .await
                .map_err(|e| NatsError::Publish(e.to_string()))?;
            // Core-NATS bestätigt nichts; Flush stellt wenigstens sicher, dass die Bytes raus sind.
            self.client
                .flush()
                .await
                .map_err(|e| NatsError::Publish(e.to_string()))?;
        }
        if let (Some(mirror), Some(subject)) = (&self.status, mirror_subject) {
            mirror.mirror(&subject, envelope);
        }
        Ok(())
    }

    async fn send<M: Message>(
        &self,
        subject: String,
        payload: &M,
        ctx: &EventContext,
    ) -> Result<Envelope, NatsError> {
        let envelope = build_envelope(payload, &self.source, ctx)?;
        self.send_envelope::<M>(subject, &envelope).await?;
        Ok(envelope)
    }
}
