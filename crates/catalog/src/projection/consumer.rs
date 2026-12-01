//! JetStream-Consumer des Catalogs: alle persistenten Events aus `VP_EVENTS`, streng der
//! Reihenfolge nach (`max_ack_pending: 1`), jeweils in einer Transaktion gespeichert und projiziert.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use async_nats::jetstream::{self, AckKind, consumer::DeliverPolicy};
use futures::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use vp_common::generated::{EncodeCompletedV1, EncodeFailedV1, Envelope};
use vp_common::nats::{ConsumerSpec, consumer_name, get_or_create_consumer};
use vp_common::runtime::HealthHandle;

use super::stall::{StallTracker, handle_result};
use super::{Outcome, apply_described};
use crate::db::Writer;
use crate::live::events::{EventBus, StoredEvent};
use crate::live::progress::LiveProgress;
use crate::naming::SharedNaming;

pub const STREAM: &str = "VP_EVENTS";
const NAK_DELAY: Duration = Duration::from_secs(5);

pub fn consumer_spec() -> ConsumerSpec {
    ConsumerSpec {
        stream: STREAM.into(),
        name: consumer_name("catalog", "vp.>"),
        filter_subject: "vp.>".into(),
        ack_wait: Duration::from_secs(60),
        max_deliver: -1,
        backoff: Vec::new(),
        max_ack_pending: 1,
        inactive_threshold: None,
        deliver_policy: DeliverPolicy::All,
    }
}

/// Removes a finished encode from the live progress view. Called after the commit, for stored
/// events and duplicates alike (`finish` is idempotent). Other event types are ignored.
pub fn finish_live_encode(progress: &LiveProgress, env: &Envelope) {
    let data = Value::Object(env.data.clone());
    let video_id = match env.type_.as_str() {
        "encode.completed" => {
            serde_json::from_value::<EncodeCompletedV1>(data).map(|p| p.video_id.to_string())
        }
        "encode.failed" => {
            serde_json::from_value::<EncodeFailedV1>(data).map(|p| p.video_id.to_string())
        }
        _ => return,
    };
    match video_id {
        Ok(id) => progress.finish(&id),
        Err(e) => {
            tracing::warn!(event = %*env.id, error = %e, "cannot read video_id of finished encode")
        }
    }
}

/// Konsumiert Events, bis `shutdown` ausgelöst wird. Die Streams müssen existieren
/// (`ensure_streams`, siehe `vp_common::runtime`).
pub async fn run(
    js: jetstream::Context,
    writer: Writer,
    naming: SharedNaming,
    events: EventBus,
    progress: Arc<LiveProgress>,
    shutdown: CancellationToken,
    health: Option<HealthHandle>,
) -> anyhow::Result<()> {
    let mut tracker = StallTracker::default();
    let mut report = |reason: Option<String>| {
        if let Some(h) = &health {
            h.set_degraded(reason);
        }
    };
    let consumer = get_or_create_consumer(&js, &consumer_spec())
        .await
        .context("cannot create catalog consumer")?;
    let mut messages = consumer.messages().await.context("cannot start pulling")?;
    loop {
        let msg = tokio::select! {
            () = shutdown.cancelled() => break,
            m = messages.next() => match m {
                Some(Ok(m)) => m,
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "catalog consumer error");
                    continue;
                }
                None => break,
            },
        };
        let env: Envelope = match serde_json::from_slice(&msg.payload) {
            Ok(e) => e,
            Err(e) => {
                tracing::error!(subject = %msg.subject, error = %e, "invalid envelope; terminated");
                let _ = msg.ack_with(AckKind::Term).await;
                continue;
            }
        };
        let w = writer.clone();
        let env_for_tx = env.clone();
        let rules = naming.get();
        match w
            .transaction(move |tx| {
                apply_described(tx, &env_for_tx, &rules).map_err(|e| match e {
                    super::ProjectionError::Db(d) => d,
                    other => crate::db::DbError::Task(other.to_string()),
                })
            })
            .await
        {
            Ok((outcome, video)) => {
                match outcome {
                    Outcome::Duplicate => {
                        tracing::debug!(event = %*env.id, "event already stored");
                    }
                    // Only after the commit, and never for duplicates.
                    Outcome::Stored => events.publish(StoredEvent {
                        envelope: env.clone(),
                        video,
                    }),
                }
                finish_live_encode(&progress, &env);
                if let Err(e) = msg.ack().await {
                    tracing::warn!(error = %e, "ack failed");
                }
                handle_result(
                    &mut tracker,
                    &env.id,
                    &msg.subject,
                    Ok(()),
                    Instant::now(),
                    &mut report,
                );
            }
            Err(e) => {
                tracing::error!(event = %*env.id, error = %e, "projection failed; will retry");
                let _ = msg.ack_with(AckKind::Nak(Some(NAK_DELAY))).await;
                handle_result(
                    &mut tracker,
                    &env.id,
                    &msg.subject,
                    Err(&e.to_string()),
                    Instant::now(),
                    &mut report,
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn consumer_spec_is_valid() {
        super::consumer_spec().validate().unwrap();
    }
}
