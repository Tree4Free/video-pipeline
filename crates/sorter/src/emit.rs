//! Veröffentlichen der Sorter-Events über NATS mit festen Event-IDs.

use vp_common::generated::Envelope;
use vp_common::message::Message;
use vp_common::nats::{EventContext, Publisher, build_envelope};

use crate::library::{EmitError, SortEmitter, SortEnvelope, SortEvent};

/// [`SortEmitter`] über den [`Publisher`]. Die ID des [`SortEnvelope`] bleibt erhalten, sodass
/// JetStream wiederholte Sendungen anhand von `Nats-Msg-Id` verwirft.
pub struct NatsSortEmitter(pub Publisher);

fn envelope_of<M: Message>(
    publisher: &Publisher,
    ev: &SortEnvelope,
    payload: &M,
) -> Result<Envelope, EmitError> {
    // Without a video the command that caused the event is the correlation.
    let mut ctx = match &ev.video_id {
        Some(v) => EventContext::for_video(v),
        None => EventContext::origin().with_correlation(ev.causation_id.clone()),
    };
    ctx.causation_id = Some(ev.causation_id.clone());
    let mut env =
        build_envelope(payload, publisher.source(), &ctx).map_err(|e| EmitError(e.to_string()))?;
    env.id = ev.id.clone();
    Ok(env)
}

async fn send<M: Message>(
    publisher: &Publisher,
    ev: &SortEnvelope,
    payload: &M,
) -> Result<(), EmitError> {
    let env = envelope_of(publisher, ev, payload)?;
    publisher
        .republish::<M>(&env)
        .await
        .map_err(|e| EmitError(e.to_string()))
}

impl SortEmitter for NatsSortEmitter {
    async fn emit(&self, ev: &SortEnvelope) -> Result<(), EmitError> {
        let p = &self.0;
        match &ev.event {
            SortEvent::ArtistAdded(e) => send(p, ev, e).await,
            SortEvent::PrerunCompleted(e) => send(p, ev, e).await,
            SortEvent::Completed(e) => send(p, ev, e).await,
            SortEvent::Unorganized(e) => send(p, ev, e).await,
            SortEvent::Rejected(e) => send(p, ev, e).await,
            SortEvent::TrashAdded(e) => send(p, ev, e).await,
            SortEvent::Failed(e) => send(p, ev, e).await,
            SortEvent::Suggested(e) => send(p, ev, e).await,
            SortEvent::Moved(e) => send(p, ev, e).await,
            SortEvent::Reencoded(e) => send(p, ev, e).await,
            SortEvent::Restored(e) => send(p, ev, e).await,
            SortEvent::Purged(e) => send(p, ev, e).await,
        }
    }
}
