//! Gemeinsame Command-Infrastruktur (Design-Doc 4.3, 9): Umschlag bauen, an NATS übergeben,
//! `202 CommandAccepted` liefern, Wiederholungen über `Idempotency-Key` abfangen.
//!
//! Die Endpunkte selbst stehen in [`super::actions`].

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_nats::HeaderMap;
use axum::Json;
use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use chrono::SecondsFormat;
use serde::Serialize;
use serde_json::{Value, json};
use vp_common::generated::Envelope;
use vp_common::message::Message;
use vp_common::nats::{EventContext, NatsError, Publisher, Source, build_envelope};

use super::AppState;
use super::auth::Session;
use super::error::ApiError;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Übergabe eines fertigen Umschlags an NATS; in Tests gemockt.
pub trait CommandPublisher: Send + Sync {
    /// Quelle für den Umschlag (`catalog@<host>`).
    fn source(&self) -> &Source;
    /// `stream = None` heißt Core-NATS, sonst JetStream mit `Nats-Msg-Id` = Event-ID.
    fn publish(
        &self,
        subject: String,
        stream: Option<&'static str>,
        envelope: Envelope,
    ) -> BoxFuture<'_, Result<(), NatsError>>;
}

/// Echte Implementierung über den gemeinsamen [`Publisher`].
pub struct NatsCommandPublisher(Publisher);

impl NatsCommandPublisher {
    pub fn new(publisher: Publisher) -> Self {
        Self(publisher)
    }
}

impl CommandPublisher for NatsCommandPublisher {
    fn source(&self) -> &Source {
        self.0.source()
    }

    fn publish(
        &self,
        subject: String,
        stream: Option<&'static str>,
        envelope: Envelope,
    ) -> BoxFuture<'_, Result<(), NatsError>> {
        Box::pin(async move {
            let bytes = serde_json::to_vec(&envelope)?;
            let js = self.0.jetstream();
            let err = |e: &dyn std::fmt::Display| NatsError::Publish(e.to_string());
            if stream.is_some() {
                let mut headers = HeaderMap::new();
                headers.insert("Nats-Msg-Id", envelope.id.as_str());
                js.publish_with_headers(subject, headers, bytes.into())
                    .await
                    .map_err(|e| err(&e))?
                    .await
                    .map_err(|e| err(&e))?;
            } else {
                let client = js.client();
                client
                    .publish(subject, bytes.into())
                    .await
                    .map_err(|e| err(&e))?;
                client.flush().await.map_err(|e| err(&e))?;
            }
            Ok(())
        })
    }
}

/// Ersatz ohne NATS-Verbindung: jedes Command scheitert mit `503`.
pub struct UnavailableCommandPublisher(Source);

impl Default for UnavailableCommandPublisher {
    fn default() -> Self {
        Self(Source::new("catalog", "localhost").expect("gültige Quelle"))
    }
}

impl CommandPublisher for UnavailableCommandPublisher {
    fn source(&self) -> &Source {
        &self.0
    }

    fn publish(
        &self,
        _: String,
        _: Option<&'static str>,
        _: Envelope,
    ) -> BoxFuture<'_, Result<(), NatsError>> {
        Box::pin(async { Err(NatsError::Connect("keine NATS-Verbindung".into())) })
    }
}

/// Wer das Command auslöst und mit welchem Wiederholungsschutz.
#[derive(Debug, Clone)]
pub struct CommandContext {
    pub requested_by: String,
    pub idempotency_key: Option<String>,
}

/// Erlaubte Länge des `Idempotency-Key` (OpenAPI: `maxLength: 64`).
pub const MAX_KEY_LEN: usize = 64;

pub fn validate_key(key: &str) -> Result<(), ApiError> {
    if key.is_empty() || key.len() > MAX_KEY_LEN || key.chars().any(char::is_control) {
        return Err(ApiError::bad_request(format!(
            "`Idempotency-Key` must be 1 to {MAX_KEY_LEN} printable characters"
        )));
    }
    Ok(())
}

impl<S: Send + Sync> FromRequestParts<S> for CommandContext {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let session = parts
            .extensions
            .get::<Session>()
            .ok_or(ApiError::Unauthorized)?;
        let idempotency_key = match parts.headers.get("idempotency-key") {
            None => None,
            Some(v) => {
                let key = v
                    .to_str()
                    .map_err(|_| ApiError::bad_request("invalid `Idempotency-Key`"))?;
                validate_key(key)?;
                Some(key.to_owned())
            }
        };
        Ok(Self {
            requested_by: session.username.clone(),
            idempotency_key,
        })
    }
}

/// Antwort `CommandAccepted` (OpenAPI).
#[derive(Debug, Clone, Serialize)]
pub struct CommandAccepted {
    pub command_id: String,
    pub subject: String,
    pub accepted_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
}

/// `202`-Antwort mit JSON-Körper (auch aus dem Idempotenz-Cache).
#[derive(Debug, Clone)]
pub struct Accepted(pub Value);

impl IntoResponse for Accepted {
    fn into_response(self) -> Response {
        (StatusCode::ACCEPTED, Json(self.0)).into_response()
    }
}

impl From<CommandAccepted> for Accepted {
    fn from(c: CommandAccepted) -> Self {
        Self(json!(c))
    }
}

/// Baut den Umschlag und übergibt ihn an NATS; liefert den veröffentlichten Umschlag, damit
/// der Aufrufer das Event selbst projizieren kann (Künstler-Endpunkte).
/// Fehlt die NATS-Verbindung oder scheitert das Veröffentlichen → `503`.
pub async fn publish_event<M: Message>(
    state: &AppState,
    payload: M,
    ev: EventContext,
) -> Result<Envelope, ApiError> {
    let publisher = &state.commands;
    let envelope = build_envelope(&payload, publisher.source(), &ev)
        .map_err(|e| ApiError::Internal(format!("cannot build envelope: {e}")))?;
    publisher
        .publish(M::SUBJECT.to_owned(), M::STREAM, envelope.clone())
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, subject = M::SUBJECT, "message not published");
            ApiError::CommandsUnavailable("command bus unavailable, retry later".into())
        })?;
    Ok(envelope)
}

/// Baut den Umschlag, übergibt ihn an NATS und liefert die Bestätigung.
/// Fehlt die NATS-Verbindung oder scheitert das Veröffentlichen → `503`.
pub async fn send<M: Message>(
    state: &AppState,
    payload: M,
    ev: EventContext,
) -> Result<CommandAccepted, ApiError> {
    let envelope = publish_event(state, payload, ev).await?;
    let accepted = CommandAccepted {
        command_id: envelope.id.to_string(),
        subject: M::SUBJECT.to_owned(),
        accepted_at: envelope.time.to_rfc3339_opts(SecondsFormat::Millis, true),
        correlation_id: envelope.correlation_id.as_ref().map(|c| c.to_string()),
    };
    tracing::info!(subject = M::SUBJECT, command_id = %accepted.command_id, "command accepted");
    Ok(accepted)
}

/// Führt `f` höchstens einmal je `Idempotency-Key` aus; Wiederholungen bekommen die
/// gespeicherte Antwort. Ohne Schlüssel läuft `f` immer. Fehler werden nicht gemerkt.
/// Zwei *gleichzeitige* Requests mit demselben Schlüssel können beide durchlaufen (kein Lock
/// zwischen `lookup` und `store`); vertretbar, weil die Handler idempotent sind.
pub async fn idempotent<F, Fut>(
    state: &AppState,
    ctx: &CommandContext,
    scope: &str,
    f: F,
) -> Result<Accepted, ApiError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Accepted, ApiError>>,
{
    let value = idempotent_value(state, ctx, scope, || async { Ok(f().await?.0) }).await?;
    Ok(Accepted(value))
}

/// Wie [`idempotent`], aber für beliebige JSON-Antworten (Status bestimmt der Aufrufer).
pub async fn idempotent_value<F, Fut>(
    state: &AppState,
    ctx: &CommandContext,
    scope: &str,
    f: F,
) -> Result<Value, ApiError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Value, ApiError>>,
{
    let Some(key) = &ctx.idempotency_key else {
        return f().await;
    };
    let cache_key = format!("{}\u{1f}{scope}\u{1f}{key}", ctx.requested_by);
    if let Some(hit) = state.idempotency.lookup(&cache_key, Instant::now()) {
        return Ok(hit);
    }
    let out = f().await?;
    state
        .idempotency
        .store(cache_key, out.clone(), Instant::now());
    Ok(out)
}

/// Gemerkte Antworten zu `Idempotency-Key`s (im Speicher; nach einem Neustart leer – die
/// Handler sind idempotent, siehe CLAUDE.md).
pub struct IdempotencyCache {
    ttl: Duration,
    max_entries: usize,
    entries: Mutex<HashMap<String, (Value, Instant)>>,
}

impl Default for IdempotencyCache {
    fn default() -> Self {
        Self::new(Duration::from_secs(24 * 3600), 10_000)
    }
}

impl IdempotencyCache {
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries,
            entries: Mutex::default(),
        }
    }

    pub fn lookup(&self, key: &str, now: Instant) -> Option<Value> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(key) {
            Some((v, at)) if now.duration_since(*at) < self.ttl => Some(v.clone()),
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    pub fn store(&self, key: String, value: Value, now: Instant) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= self.max_entries && !map.contains_key(&key) {
            let ttl = self.ttl;
            map.retain(|_, (_, at)| now.duration_since(*at) < ttl);
            if map.len() >= self.max_entries
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(key, (value, now));
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idempotency_returns_cached() {
        let c = IdempotencyCache::default();
        let now = Instant::now();
        assert!(c.lookup("k", now).is_none());
        c.store("k".into(), json!({"a": 1}), now);
        assert_eq!(c.lookup("k", now), Some(json!({"a": 1})));
        assert!(c.lookup("other", now).is_none());
    }

    #[test]
    fn idempotency_ttl_expires() {
        let c = IdempotencyCache::new(Duration::from_secs(10), 10);
        let t0 = Instant::now();
        c.store("k".into(), json!(1), t0);
        assert!(c.lookup("k", t0 + Duration::from_secs(9)).is_some());
        assert!(c.lookup("k", t0 + Duration::from_secs(10)).is_none());
        assert!(c.is_empty(), "expired entry is dropped");
    }

    #[test]
    fn idempotency_evicts_oldest_when_full() {
        let c = IdempotencyCache::new(Duration::from_secs(100), 2);
        let t0 = Instant::now();
        c.store("a".into(), json!(1), t0);
        c.store("b".into(), json!(2), t0 + Duration::from_secs(1));
        c.store("c".into(), json!(3), t0 + Duration::from_secs(2));
        assert_eq!(c.len(), 2);
        assert!(c.lookup("a", t0 + Duration::from_secs(3)).is_none());
        assert!(c.lookup("c", t0 + Duration::from_secs(3)).is_some());
    }

    #[test]
    fn invalid_key_400() {
        assert!(validate_key("01JD80A2B4C6D8E0F1G3H5J7K9").is_ok());
        assert!(validate_key("").is_err());
        assert!(validate_key(&"x".repeat(MAX_KEY_LEN + 1)).is_err());
        assert!(validate_key("a\nb").is_err());
    }
}
