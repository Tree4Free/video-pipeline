//! Domain events and the in-process event bus.
//!
//! Modules announce what happened through [`EventBus::publish`]. Subscribers are the
//! catalog (persists the per-video timeline), the web UI (live updates via SSE) and other
//! modules that react to a step. Durable work is never driven by the bus alone: it is
//! queued in the persistent job table first, so a missed event costs at most a UI refresh.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::ids::{ArtistId, VideoId};
use crate::paths::LogicalPath;

/// Why a file was rejected. Every rejected file is moved to `rejected/<id>/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RejectReason {
    UnsupportedExtension,
    ProbeFailed,
    NoVideoStream,
    TooShort,
    HashFailed,
    SortNoRule,
    Manual,
}

impl RejectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            RejectReason::UnsupportedExtension => "UNSUPPORTED_EXTENSION",
            RejectReason::ProbeFailed => "PROBE_FAILED",
            RejectReason::NoVideoStream => "NO_VIDEO_STREAM",
            RejectReason::TooShort => "TOO_SHORT",
            RejectReason::HashFailed => "HASH_FAILED",
            RejectReason::SortNoRule => "SORT_NO_RULE",
            RejectReason::Manual => "MANUAL",
        }
    }
}

/// How a duplicate was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchType {
    /// Bit-identical (same SHA-256).
    Exact,
    /// Perceptually the same video in both directions.
    Perceptual,
    /// One video is contained in the other.
    Partial,
}

/// What happened. Serialized with a `type` tag, stored as JSON in the event log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventKind {
    /// A file in the inbox was taken over into `work/<id>/`.
    VideoIngested {
        original_name: String,
        inbox_path: LogicalPath,
        path: LogicalPath,
    },
    /// A file from an existing library was imported without moving it.
    VideoImported { path: LogicalPath },
    /// `ffprobe` succeeded.
    VideoProbed {
        duration_s: f64,
        width: u32,
        height: u32,
        video_codec: String,
    },
    /// The file was moved to `rejected/<id>/`.
    VideoRejected {
        reason: RejectReason,
        detail: String,
    },
    /// A hash job was queued.
    HashQueued,
    /// A hash worker leased the job.
    HashStarted { worker: String },
    /// Progress of a running hash job. Not persisted.
    HashProgress { worker: String, percent: f32 },
    /// Frame hashes were stored.
    VideoHashed {
        worker: String,
        frames: u32,
        profile: String,
    },
    /// No duplicate found.
    VideoUnique,
    /// A duplicate of an existing video was found.
    DuplicateDetected {
        existing_id: VideoId,
        match_type: MatchType,
    },
    /// A duplicate decision was made in the UI.
    DuplicateResolved { action: String },
    /// The video was filed into the library.
    VideoStored {
        path: LogicalPath,
        artist: Option<String>,
        title: String,
        rule: String,
    },
    /// No artist could be derived; filed into the unsorted folder.
    VideoUnorganized {
        path: LogicalPath,
        /// Artist read from the file name that is not in the artist list.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggested_artist: Option<String>,
    },
    /// A file was moved to the trash.
    VideoTrashed { path: LogicalPath },
    /// An artist was added to the artist list.
    ArtistAdded { artist_id: ArtistId, name: String },
    /// An artist got another name.
    ArtistRenamed {
        artist_id: ArtistId,
        name: String,
        old_name: String,
    },
    /// An alias was added or removed.
    ArtistAliasesChanged { artist_id: ArtistId, name: String },
    /// Another artist was merged into this one and no longer exists.
    ArtistMerged {
        artist_id: ArtistId,
        name: String,
        merged_id: ArtistId,
        merged_name: String,
        /// External data of the artist that no longer exists, keyed by extension id.
        merged_external: serde_json::Value,
    },
    /// An artist was deleted.
    ArtistDeleted {
        artist_id: ArtistId,
        name: String,
        /// External data the artist had, keyed by extension id.
        external: serde_json::Value,
    },
    /// A hash worker completed the handshake.
    WorkerConnected { worker: String },
    /// A hash worker closed its session or its session expired.
    WorkerDisconnected { worker: String },
}

/// `type` tags of the video and artist events that extensions can react to.
pub const HOOK_EVENTS: [&str; 18] = [
    "video_ingested",
    "video_imported",
    "video_probed",
    "video_rejected",
    "hash_queued",
    "hash_started",
    "video_hashed",
    "video_unique",
    "duplicate_detected",
    "duplicate_resolved",
    "video_stored",
    "video_unorganized",
    "video_trashed",
    "artist_added",
    "artist_renamed",
    "artist_aliases_changed",
    "artist_merged",
    "artist_deleted",
];

impl EventKind {
    /// The artist an artist event is about.
    pub fn artist_id(&self) -> Option<ArtistId> {
        match self {
            EventKind::ArtistAdded { artist_id, .. }
            | EventKind::ArtistRenamed { artist_id, .. }
            | EventKind::ArtistAliasesChanged { artist_id, .. }
            | EventKind::ArtistMerged { artist_id, .. }
            | EventKind::ArtistDeleted { artist_id, .. } => Some(*artist_id),
            _ => None,
        }
    }

    /// Transient events go to live subscribers only and are not stored in the event log.
    pub fn is_transient(&self) -> bool {
        matches!(self, EventKind::HashProgress { .. })
    }

    /// The `type` tag, e.g. `video_ingested`.
    pub fn type_name(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.get("type").and_then(|t| t.as_str().map(str::to_owned)))
            .unwrap_or_default()
    }
}

/// An event with identity and time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// ULID; sorts by creation time.
    pub id: String,
    pub time: DateTime<Utc>,
    pub video_id: Option<VideoId>,
    #[serde(flatten)]
    pub kind: EventKind,
}

/// Monotonic ULIDs: events created in the same millisecond still sort in creation order.
fn next_id() -> String {
    static GENERATOR: std::sync::Mutex<Option<ulid::Generator>> = std::sync::Mutex::new(None);
    let mut guard = GENERATOR.lock().unwrap_or_else(|e| e.into_inner());
    let generator = guard.get_or_insert_with(ulid::Generator::new);
    generator
        .generate()
        // Overflow within one millisecond (2^80 ids): fall back to a fresh random id.
        .unwrap_or_else(|_| ulid::Ulid::generate())
        .to_string()
}

impl Event {
    pub fn new(video_id: Option<VideoId>, kind: EventKind) -> Self {
        Self {
            id: next_id(),
            time: Utc::now(),
            video_id,
            kind,
        }
    }
}

/// Broadcast bus for [`Event`]s. Cheap to clone.
///
/// Slow subscribers lose the oldest events (`RecvError::Lagged`); the bus never blocks a
/// publisher.
#[derive(Debug, Clone)]
pub struct EventBus {
    tx: broadcast::Sender<Arc<Event>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(1));
        Self { tx }
    }

    /// Publishes an event; returns it for convenience.
    pub fn publish(&self, video_id: Option<VideoId>, kind: EventKind) -> Arc<Event> {
        let event = Arc::new(Event::new(video_id, kind));
        // No subscribers is fine.
        let _ = self.tx.send(event.clone());
        event
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_with_type_tag() {
        let event = Event::new(
            Some(VideoId(7)),
            EventKind::VideoRejected {
                reason: RejectReason::TooShort,
                detail: "1.2 s".into(),
            },
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "video_rejected");
        assert_eq!(json["reason"], "TOO_SHORT");
        assert_eq!(json["video_id"], 7);
        let back: Event = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);
        assert_eq!(event.kind.type_name(), "video_rejected");
    }

    #[test]
    fn progress_is_transient() {
        assert!(
            EventKind::HashProgress {
                worker: "w".into(),
                percent: 1.0
            }
            .is_transient()
        );
        assert!(!EventKind::VideoUnique.is_transient());
        assert!(HOOK_EVENTS.contains(&EventKind::VideoUnique.type_name().as_str()));
    }

    #[tokio::test]
    async fn bus_delivers_to_subscribers() {
        let bus = EventBus::new(8);
        let mut rx = bus.subscribe();
        bus.publish(Some(VideoId(1)), EventKind::HashQueued);
        let got = rx.recv().await.unwrap();
        assert_eq!(got.video_id, Some(VideoId(1)));
        assert_eq!(got.kind, EventKind::HashQueued);
    }
}
