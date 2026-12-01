//! Consumer: Namenskonvention, Anlegen und Verarbeitungsschleife.
//!
//! **Namenskonvention** (verbindlich für Rust und Python, Rechte in `deploy/nats/nats.conf`):
//! `<service>-<subject ohne "vp.">`, wobei `.` und `_` zu `-`, `>` zu `all` und `*` zu `any`
//! werden. Es gibt nur feste Namen je (Service, Subject): `nats.conf` erlaubt genau diese. Nachrichten,
//! die jede Instanz sehen muss (Pause/Resume, Job-Commands, Künstler-Events), laufen nicht über
//! Consumer, sondern über Core-Abos ([`super::broadcast`]).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::{
    self, AckKind,
    consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull},
};
use futures::StreamExt;
use tokio::time::{Instant, interval_at};
use tokio_util::sync::CancellationToken;

use super::decode::{Incoming, decode};
use super::processed::ProcessedStore;
use super::streams::stream_for_subject;
use super::{NatsError, js_err};
use crate::message::Message;
use crate::pause::PauseGate;

pub const DEFAULT_ACK_WAIT: Duration = Duration::from_secs(30);
pub const DEFAULT_MAX_DELIVER: i64 = 10;
pub const DEFAULT_BACKOFF: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

fn subject_slug(subject: &str) -> String {
    subject
        .strip_prefix("vp.")
        .unwrap_or(subject)
        .split('.')
        .map(|t| match t {
            ">" => "all".to_string(),
            "*" => "any".to_string(),
            t => t.replace('_', "-"),
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// `analyzer` + `vp.match.completed` → `analyzer-match-completed`.
pub fn consumer_name(service: &str, subject: &str) -> String {
    format!("{service}-{}", subject_slug(subject))
}

/// Konfiguration eines Pull-Consumers (immer `name` = `durable_name`, genau ein Filter).
#[derive(Debug, Clone)]
pub struct ConsumerSpec {
    pub stream: String,
    pub name: String,
    pub filter_subject: String,
    pub ack_wait: Duration,
    pub max_deliver: i64,
    /// Redelivery delays. NATS requires `max_deliver == -1 || max_deliver > backoff.len()`
    /// (error 10116 otherwise; see [`ConsumerSpec::validate`]). A non-empty backoff also makes the
    /// server override `ack_wait` with `backoff[0]`.
    pub backoff: Vec<Duration>,
    pub max_ack_pending: i64,
    pub inactive_threshold: Option<Duration>,
    pub deliver_policy: DeliverPolicy,
}

impl ConsumerSpec {
    fn base(stream: String, name: String, subject: &str) -> Self {
        Self {
            stream,
            name,
            filter_subject: subject.to_string(),
            ack_wait: DEFAULT_ACK_WAIT,
            max_deliver: DEFAULT_MAX_DELIVER,
            backoff: DEFAULT_BACKOFF.to_vec(),
            max_ack_pending: 1000,
            inactive_threshold: None,
            deliver_policy: DeliverPolicy::All,
        }
    }

    fn stream_of(subject: &str) -> String {
        stream_for_subject(subject)
            .unwrap_or_else(|| panic!("Subject {subject} gehört zu keinem JetStream-Stream"))
    }

    /// Dauerhafter Consumer eines Dienstes (alle Instanzen teilen sich den Namen).
    ///
    /// # Panics
    /// Wenn `subject` zu keinem Stream gehört (Programmierfehler, z. B. Core-Subject).
    pub fn durable(service: &str, subject: &str) -> Self {
        Self::base(
            Self::stream_of(subject),
            consumer_name(service, subject),
            subject,
        )
    }

    /// Consumer auf einer Work-Queue: Instanzen mit gleichem Namen teilen sich die Jobs; je
    /// Subject darf es nur einen Consumer geben (Server-Regel für Work-Queue-Streams).
    pub fn work_queue(service: &str, subject: &str) -> Self {
        Self {
            max_ack_pending: 16,
            ..Self::durable(service, subject)
        }
    }

    /// Checks the NATS rule `max_deliver == -1 || max_deliver > backoff.len()` before the
    /// server rejects the consumer with error 10116.
    pub fn validate(&self) -> Result<(), NatsError> {
        let ok = self.max_deliver == -1
            || (self.max_deliver > 0 && self.max_deliver > self.backoff.len() as i64);
        if ok {
            Ok(())
        } else {
            Err(NatsError::Config(format!(
                "Consumer {}: max_deliver {} muss -1 oder > Länge der Backoff-Liste ({}) sein",
                self.name,
                self.max_deliver,
                self.backoff.len()
            )))
        }
    }

    fn pull_config(&self) -> pull::Config {
        pull::Config {
            name: Some(self.name.clone()),
            durable_name: Some(self.name.clone()),
            filter_subject: self.filter_subject.clone(),
            ack_policy: AckPolicy::Explicit,
            ack_wait: self.ack_wait,
            max_deliver: self.max_deliver,
            backoff: self.backoff.clone(),
            max_ack_pending: self.max_ack_pending,
            inactive_threshold: self.inactive_threshold.unwrap_or_default(),
            deliver_policy: self.deliver_policy,
            ..Default::default()
        }
    }
}

/// Legt den Consumer an bzw. aktualisiert ihn (`CONSUMER.CREATE.<stream>.<name>.<filter>`).
pub async fn get_or_create_consumer(
    js: &jetstream::Context,
    spec: &ConsumerSpec,
) -> Result<PullConsumer, NatsError> {
    spec.validate()?;
    let stream = js.get_stream(&spec.stream).await.map_err(js_err)?;
    stream
        .create_consumer(spec.pull_config())
        .await
        .map_err(js_err)
}

/// Ergebnis eines fehlgeschlagenen Handlers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HandlerError {
    /// Vorübergehend (z. B. Freigabe nicht erreichbar): erneut zustellen mit Backoff.
    #[error("vorübergehender Fehler: {0}")]
    Retry(String),
    /// Dauerhaft: nicht erneut zustellen.
    #[error("dauerhafter Fehler: {0}")]
    Permanent(String),
}

/// Handle auf die laufende Zustellung; billig zu klonen.
#[derive(Clone)]
pub struct Delivery {
    msg: Arc<jetstream::Message>,
    attempt: u64,
    max_deliver: i64,
}

impl Delivery {
    /// Wievielte Zustellung (1 = erste).
    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    /// Configured `max_deliver` of the consumer (`-1`: unlimited).
    pub fn max_deliver(&self) -> i64 {
        self.max_deliver
    }

    /// Letzter Versuch? Danach wird nicht mehr zugestellt.
    pub fn is_last_attempt(&self) -> bool {
        self.max_deliver > 0 && self.attempt >= self.max_deliver as u64
    }

    /// Verlängert `ack_wait` (für lange Jobs; [`run_consumer`] tut das automatisch).
    pub async fn in_progress(&self) -> Result<(), NatsError> {
        self.msg.ack_with(AckKind::Progress).await.map_err(js_err)
    }
}

/// Wie [`run_consumer_with`] mit einem Handler gleichzeitig.
pub async fn run_consumer<M, H, Fut, S>(
    consumer: PullConsumer,
    store: &S,
    handler: H,
    shutdown: CancellationToken,
) -> Result<(), NatsError>
where
    M: Message,
    H: Fn(Incoming<M>, Delivery) -> Fut,
    Fut: Future<Output = Result<(), HandlerError>>,
    S: ProcessedStore,
{
    run_consumer_with(consumer, store, handler, shutdown, 1).await
}

/// Verarbeitungsschleife: dekodieren → Duplikat? → Handler (mit automatischem `in_progress`)
/// → Event-ID merken → `ack`. Dekodierfehler werden mit `term` verworfen (keine Endlosschleife).
/// Nach `shutdown` werden laufende Handler zu Ende geführt.
pub async fn run_consumer_with<M, H, Fut, S>(
    consumer: PullConsumer,
    store: &S,
    handler: H,
    shutdown: CancellationToken,
    max_concurrent: usize,
) -> Result<(), NatsError>
where
    M: Message,
    H: Fn(Incoming<M>, Delivery) -> Fut,
    Fut: Future<Output = Result<(), HandlerError>>,
    S: ProcessedStore,
{
    let max_concurrent = max_concurrent.max(1);
    let config = consumer.cached_info().config.clone();
    let params = Params {
        ack_wait: if config.ack_wait.is_zero() {
            DEFAULT_ACK_WAIT
        } else {
            config.ack_wait
        },
        max_deliver: config.max_deliver,
        backoff: config.backoff.clone(),
    };
    // Nur so viele Nachrichten vorab holen, wie parallel verarbeitet werden – sonst läuft
    // `ack_wait` für wartende Nachrichten ab und Work-Queues verteilen schlecht.
    let messages = consumer
        .stream()
        .max_messages_per_batch(max_concurrent)
        .messages()
        .await
        .map_err(js_err)?;
    messages
        .take_until(shutdown.cancelled())
        .for_each_concurrent(max_concurrent, |res| async {
            match res {
                Ok(msg) => process::<M, _, _, _>(msg, store, &handler, &params).await,
                Err(e) => tracing::warn!(error = %e, "Consumer-Stream meldet Fehler"),
            }
        })
        .await;
    Ok(())
}

/// Wie [`run_consumer_with`], aber mit Pause: Solange `gate` pausiert, werden keine neuen
/// Nachrichten verarbeitet. Beim Pausieren laufen begonnene Handler zu Ende, der Nachrichtenstrom
/// wird geschlossen (vorab geholte, noch nicht begonnene Nachrichten – höchstens `max_concurrent`
/// – werden nach `ack_wait` erneut zugestellt); nach dem Fortsetzen wird er neu geöffnet.
pub async fn run_consumer_gated<M, H, Fut, S>(
    consumer: PullConsumer,
    store: &S,
    handler: H,
    shutdown: CancellationToken,
    max_concurrent: usize,
    mut gate: PauseGate,
) -> Result<(), NatsError>
where
    M: Message,
    H: Fn(Incoming<M>, Delivery) -> Fut,
    Fut: Future<Output = Result<(), HandlerError>>,
    S: ProcessedStore,
{
    loop {
        tokio::select! {
            _ = gate.wait_until_running() => {}
            _ = shutdown.cancelled() => return Ok(()),
        }
        if shutdown.is_cancelled() {
            return Ok(());
        }
        let stop = shutdown.child_token();
        let mut watcher_gate = gate.clone();
        let watcher_stop = stop.clone();
        let watcher = async move {
            tokio::select! {
                _ = watcher_gate.wait_until_paused() => watcher_stop.cancel(),
                _ = watcher_stop.cancelled() => {}
            }
        };
        let (res, ()) = tokio::join!(
            run_consumer_with(
                consumer.clone(),
                store,
                &handler,
                stop.clone(),
                max_concurrent
            ),
            watcher
        );
        res?;
        if shutdown.is_cancelled() {
            return Ok(());
        }
    }
}

struct Params {
    ack_wait: Duration,
    max_deliver: i64,
    backoff: Vec<Duration>,
}

impl Params {
    fn backoff_for(&self, attempt: u64) -> Duration {
        let idx = (attempt.saturating_sub(1) as usize).min(self.backoff.len().saturating_sub(1));
        self.backoff
            .get(idx)
            .copied()
            .unwrap_or(Duration::from_secs(5))
    }
}

async fn process<M, H, Fut, S>(msg: jetstream::Message, store: &S, handler: &H, p: &Params)
where
    M: Message,
    H: Fn(Incoming<M>, Delivery) -> Fut,
    Fut: Future<Output = Result<(), HandlerError>>,
    S: ProcessedStore,
{
    let attempt = msg.info().map(|i| i.delivered.max(1) as u64).unwrap_or(1);
    let subject = msg.subject.to_string();
    let incoming = match decode::<M>(&msg.payload) {
        Ok(i) => i,
        Err(e) => {
            tracing::error!(%subject, error = %e, "Nachricht nicht dekodierbar, wird verworfen (term)");
            log_err(msg.ack_with(AckKind::Term).await);
            return;
        }
    };
    let id = incoming.envelope.id.clone();

    match store.is_processed(&id).await {
        Ok(true) => {
            tracing::info!(%subject, event_id = %*id, "doppelte Zustellung, bereits verarbeitet");
            log_err(msg.double_ack().await);
            return;
        }
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(%subject, event_id = %*id, error = %e, "Prüfung auf Duplikat fehlgeschlagen");
            log_err(
                msg.ack_with(AckKind::Nak(Some(p.backoff_for(attempt))))
                    .await,
            );
            return;
        }
    }

    let delivery = Delivery {
        msg: Arc::new(msg),
        attempt,
        max_deliver: p.max_deliver,
    };
    let result =
        run_with_progress(handler(incoming, delivery.clone()), &delivery, p.ack_wait).await;
    let msg = &delivery.msg;

    match result {
        Ok(()) => {
            // Erst merken, dann bestätigen: ein Absturz dazwischen führt nur zu einer erneuten
            // Zustellung, die als Duplikat erkannt wird.
            if let Err(e) = store.mark_processed(&id).await {
                tracing::warn!(%subject, event_id = %*id, error = %e, "Event-ID nicht gespeichert");
            }
            log_err(msg.double_ack().await);
        }
        Err(HandlerError::Permanent(reason)) => {
            tracing::error!(%subject, event_id = %*id, attempt, %reason, "Handler: dauerhafter Fehler (term)");
            log_err(msg.ack_with(AckKind::Term).await);
        }
        Err(HandlerError::Retry(reason)) if delivery.is_last_attempt() => {
            tracing::error!(%subject, event_id = %*id, attempt, %reason, "Handler: letzter Versuch fehlgeschlagen (term)");
            log_err(msg.ack_with(AckKind::Term).await);
        }
        Err(HandlerError::Retry(reason)) => {
            let delay = p.backoff_for(attempt);
            tracing::warn!(%subject, event_id = %*id, attempt, %reason, ?delay, "Handler: Wiederholung");
            log_err(msg.ack_with(AckKind::Nak(Some(delay))).await);
        }
    }
}

/// Führt den Handler aus und sendet währenddessen alle `ack_wait / 2` ein `in_progress`.
async fn run_with_progress<F>(fut: F, delivery: &Delivery, ack_wait: Duration) -> F::Output
where
    F: Future,
{
    let period = (ack_wait / 2).max(Duration::from_millis(100));
    let mut ticker = interval_at(Instant::now() + period, period);
    tokio::pin!(fut);
    loop {
        tokio::select! {
            out = &mut fut => return out,
            _ = ticker.tick() => {
                if let Err(e) = delivery.in_progress().await {
                    tracing::warn!(error = %e, "in_progress fehlgeschlagen");
                }
            }
        }
    }
}

fn log_err<E: std::fmt::Display>(r: Result<(), E>) {
    if let Err(e) = r {
        tracing::warn!(error = %e, "Ack/Nak/Term fehlgeschlagen");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumer_name_examples() {
        assert_eq!(
            consumer_name("analyzer", "vp.match.completed"),
            "analyzer-match-completed"
        );
        assert_eq!(
            consumer_name("encoder", "vp.encode.requested.av1_svt_essential"),
            "encoder-encode-requested-av1-svt-essential"
        );
        assert_eq!(
            consumer_name("hash-worker", "vp.hash.requested"),
            "hash-worker-hash-requested"
        );
        assert_eq!(consumer_name("sorter", "vp.job.>"), "sorter-job-all");
        assert_eq!(
            consumer_name("encoder", "vp.encode.requested.*"),
            "encoder-encode-requested-any"
        );
    }

    #[test]
    fn spec_constructors() {
        let d = ConsumerSpec::durable("analyzer", "vp.match.completed");
        assert_eq!(d.stream, "VP_EVENTS");
        assert!(d.max_deliver > d.backoff.len() as i64);
        let w = ConsumerSpec::work_queue("hash-worker", "vp.hash.requested");
        assert_eq!(w.stream, "VP_HASH");
    }

    fn spec_with(max_deliver: i64, backoff_len: usize) -> ConsumerSpec {
        let mut s = ConsumerSpec::durable("analyzer", "vp.match.completed");
        s.max_deliver = max_deliver;
        s.backoff = vec![Duration::from_secs(1); backoff_len];
        s
    }

    #[test]
    fn validate_enforces_max_deliver_rule() {
        for (md, bl) in [(6, 5), (-1, 5), (-1, 0), (1, 0)] {
            assert!(spec_with(md, bl).validate().is_ok(), "{md}/{bl}");
        }
        for (md, bl) in [(4, 5), (5, 5), (0, 0), (-2, 0)] {
            assert!(
                matches!(spec_with(md, bl).validate(), Err(NatsError::Config(_))),
                "{md}/{bl}"
            );
        }
    }

    #[test]
    fn default_specs_are_valid() {
        ConsumerSpec::durable("analyzer", "vp.match.completed")
            .validate()
            .unwrap();
        ConsumerSpec::work_queue("hash-worker", "vp.hash.requested")
            .validate()
            .unwrap();
    }

    #[test]
    fn backoff_clamps_to_last_step() {
        let p = Params {
            ack_wait: DEFAULT_ACK_WAIT,
            max_deliver: 10,
            backoff: DEFAULT_BACKOFF.to_vec(),
        };
        assert_eq!(p.backoff_for(1), Duration::from_secs(1));
        assert_eq!(p.backoff_for(5), Duration::from_secs(600));
        assert_eq!(p.backoff_for(9), Duration::from_secs(600));
    }
}
