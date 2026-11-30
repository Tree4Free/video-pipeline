//! Broadcast-Abos über Core-NATS (Pause/Resume, Job-Commands, Künstler-Events).
//!
//! Nachrichten, die **jede Instanz** eines Dienstes sehen muss, werden nicht über
//! JetStream-Consumer je Instanz gelesen (deren Namen kennt `nats.conf` zur Deploy-Zeit nicht,
//! und verwaiste Consumer würden sich ansammeln), sondern über ein normales Core-Abo auf das
//! Subject. Die Nachrichten liegen weiter im Stream (Event-Log), das Abo liefert nur „ab jetzt“.
//!
//! Semantik: höchstens einmal. Wer sie während eines Reconnects verpasst, bekommt sie nicht
//! nachgeliefert; ein fehlgeschlagener Handler wird nicht wiederholt (nur geloggt). Duplikate
//! (z. B. Republish) filtert der [`ProcessedStore`].

use std::future::Future;
use std::marker::PhantomData;

use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use super::NatsError;
use super::decode::{Incoming, decode};
use super::processed::ProcessedStore;
use crate::message::Message;
use crate::pause::PauseGate;

/// Laufendes Core-Abo auf ein Broadcast-Subject, Nachrichten vom Typ `M`.
pub struct BroadcastSubscription<M> {
    subject: String,
    sub: async_nats::Subscriber,
    _marker: PhantomData<fn() -> M>,
}

/// Abonniert `subject` (sofort; ab hier gepufferte Nachrichten gehen nicht verloren).
pub async fn subscribe_broadcast<M: Message>(
    client: &async_nats::Client,
    subject: &str,
) -> Result<BroadcastSubscription<M>, NatsError> {
    let sub = client
        .subscribe(subject.to_string())
        .await
        .map_err(|e| NatsError::Connect(format!("subscribe {subject}: {e}")))?;
    Ok(BroadcastSubscription {
        subject: subject.to_string(),
        sub,
        _marker: PhantomData,
    })
}

impl<M: Message> BroadcastSubscription<M> {
    /// Verarbeitet Nachrichten nacheinander bis `shutdown`. Mit `gate` wird während der Pause
    /// nichts verarbeitet (Nachrichten bleiben im Abo gepuffert).
    pub async fn run<H, Fut, S>(
        mut self,
        store: &S,
        handler: H,
        shutdown: CancellationToken,
        gate: Option<PauseGate>,
    ) where
        H: Fn(Incoming<M>) -> Fut,
        Fut: Future<Output = Result<(), super::HandlerError>>,
        S: ProcessedStore,
    {
        let mut gate = gate;
        loop {
            let next = tokio::select! {
                () = shutdown.cancelled() => return,
                msg = self.sub.next() => msg,
            };
            let Some(msg) = next else { return };
            if let Some(gate) = gate.as_mut() {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = gate.wait_until_running() => {}
                }
            }
            handle_message::<M, _, _, _>(&self.subject, &msg.payload, store, &handler).await;
        }
    }
}

/// Dekodieren → Duplikat? → Handler → Event-ID merken. Fehler werden nur geloggt.
pub(crate) async fn handle_message<M, H, Fut, S>(
    subject: &str,
    payload: &[u8],
    store: &S,
    handler: &H,
) -> bool
where
    M: Message,
    H: Fn(Incoming<M>) -> Fut,
    Fut: Future<Output = Result<(), super::HandlerError>>,
    S: ProcessedStore,
{
    let incoming = match decode::<M>(payload) {
        Ok(i) => i,
        Err(e) => {
            tracing::error!(%subject, error = %e, "broadcast message not decodable, dropped");
            return false;
        }
    };
    let id = incoming.envelope.id.clone();
    match store.is_processed(&id).await {
        Ok(true) => {
            tracing::debug!(%subject, event_id = %*id, "duplicate broadcast, skipped");
            return false;
        }
        Ok(false) => {}
        Err(e) => {
            // Better to handle twice than to lose a command; handlers are idempotent.
            tracing::warn!(%subject, event_id = %*id, error = %e, "duplicate check failed");
        }
    }
    match handler(incoming).await {
        Ok(()) => {
            if let Err(e) = store.mark_processed(&id).await {
                tracing::warn!(%subject, event_id = %*id, error = %e, "event id not stored");
            }
            true
        }
        Err(e) => {
            tracing::warn!(%subject, event_id = %*id, error = %e, "broadcast handler failed (not retried)");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::generated::ServicePauseV1;
    use crate::nats::{HandlerError, MemoryProcessedStore};

    fn pause_bytes() -> Vec<u8> {
        let example = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../schemas/examples/service.pause.v1.json"),
        )
        .expect("example");
        example.into_bytes()
    }

    #[tokio::test]
    async fn dedupes_by_event_id_and_does_not_mark_failures() {
        let store = MemoryProcessedStore::new(10);
        let calls = AtomicUsize::new(0);
        let ok = |_: Incoming<ServicePauseV1>| async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };
        let bytes = pause_bytes();
        assert!(handle_message::<ServicePauseV1, _, _, _>("s", &bytes, &store, &ok).await);
        assert!(!handle_message::<ServicePauseV1, _, _, _>("s", &bytes, &store, &ok).await);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let store = MemoryProcessedStore::new(10);
        let fail = |_: Incoming<ServicePauseV1>| async { Err(HandlerError::Retry("x".into())) };
        assert!(!handle_message::<ServicePauseV1, _, _, _>("s", &bytes, &store, &fail).await);
        // not marked: a second attempt runs the handler again
        assert!(handle_message::<ServicePauseV1, _, _, _>("s", &bytes, &store, &ok).await);
    }

    #[tokio::test]
    async fn drops_undecodable_messages() {
        let store = MemoryProcessedStore::new(10);
        let ok = |_: Incoming<ServicePauseV1>| async { Ok(()) };
        assert!(!handle_message::<ServicePauseV1, _, _, _>("s", b"not json", &store, &ok).await);
    }
}
