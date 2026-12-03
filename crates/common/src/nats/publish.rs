//! Typisiertes Veröffentlichen.

use std::time::Duration;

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
    flush_timeout: Duration,
    status: Option<StatusMirror>,
}

/// Upper bound for the flush after a core publish. `Client::flush` has no timeout of its own and
/// never returns while the connection is down (#299).
const DEFAULT_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

impl Publisher {
    pub fn new(client: Client, source: Source) -> Self {
        let js = jetstream::new(client.clone());
        Self {
            client,
            js,
            source,
            flush_timeout: DEFAULT_FLUSH_TIMEOUT,
            status: None,
        }
    }

    /// Mirrors every successfully published event to the status pipe (`VP_STATUS_PIPE`, #303).
    #[must_use]
    pub fn with_status_mirror(mut self, mirror: Option<StatusMirror>) -> Self {
        self.status = mirror;
        self
    }

    /// Overrides the flush timeout for core publishes (default 5 s).
    pub fn with_flush_timeout(mut self, timeout: Duration) -> Self {
        self.flush_timeout = timeout;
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
            tokio::time::timeout(self.flush_timeout, self.client.flush())
                .await
                .map_err(|_| {
                    NatsError::Publish(format!(
                        "flush timed out after {:?}: NATS not reachable",
                        self.flush_timeout
                    ))
                })?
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

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::generated::ServiceName;
    use crate::heartbeat::{ServiceState, build_heartbeat};
    use crate::nats::{NatsConfig, StreamSetup, connect};
    use crate::runtime::ServiceInfo;

    #[tokio::test]
    async fn core_publish_flush_times_out_without_server() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let client = connect(&NatsConfig::new(format!("nats://127.0.0.1:{port}"), "t"))
            .await
            .unwrap();
        let publisher = Publisher::new(client, Source::new("sorter", "t").unwrap())
            .with_flush_timeout(Duration::from_millis(200));
        let info = ServiceInfo {
            service: ServiceName::Sorter,
            version: "test",
            commit: "unknown",
            stream_setup: StreamSetup::CreateOnly,
        };
        let hb = build_heartbeat(
            &info,
            "sorter@t",
            "t",
            chrono::Utc::now(),
            Duration::from_secs(1),
            &ServiceState::default(),
        );
        let started = Instant::now();
        let res = tokio::time::timeout(
            Duration::from_secs(1),
            publisher.publish(&hb, &EventContext::origin()),
        )
        .await
        .expect("publish must not hang");
        assert!(matches!(res, Err(NatsError::Publish(_))), "{res:?}");
        assert!(started.elapsed() >= Duration::from_millis(150));
    }
}
