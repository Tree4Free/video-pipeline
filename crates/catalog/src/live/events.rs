//! Internal broadcast of persisted events (projection → WebSocket, Design-Doc 4.3, 9).
//!
//! The projection publishes every event that was newly stored (never a duplicate), after the
//! transaction committed. The WebSocket sessions subscribe; no NATS is needed to test them.

use std::sync::Arc;

use serde::Serialize;
use tokio::sync::broadcast;
use vp_common::generated::Envelope;

/// Default capacity of the bus; a session that falls further behind is dropped as slow.
pub const DEFAULT_CAPACITY: usize = 1024;

/// Small video projection attached to an event (`video` in the WebSocket `event` message).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VideoShort {
    pub id: i64,
    pub status: String,
    pub status_changed: bool,
    /// `encode_status` (second state machine, v0.7).
    pub encode_status: String,
    pub encode_status_changed: bool,
}

/// A persisted and projected event.
#[derive(Debug, Clone)]
pub struct StoredEvent {
    pub envelope: Envelope,
    pub video: Option<VideoShort>,
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<Arc<StoredEvent>>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity.max(1)).0,
        }
    }

    /// Publishes to all current subscribers; having none is fine.
    pub fn publish(&self, event: StoredEvent) {
        let _ = self.tx.send(Arc::new(event));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<StoredEvent>> {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}
