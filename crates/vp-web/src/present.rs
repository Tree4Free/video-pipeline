//! Display helpers shared by the pages.

use vp_core::events::{Event, EventKind};

/// One line of the event feed or a video timeline.
#[derive(Debug, Clone)]
pub struct EventLine {
    pub time: String,
    pub video_id: Option<i64>,
    pub text: String,
}

impl EventLine {
    pub fn new(e: &Event) -> Self {
        Self {
            time: e.time.format("%Y-%m-%d %H:%M:%S").to_string(),
            video_id: e.video_id.map(|v| v.0),
            text: describe(&e.kind),
        }
    }
}

/// Human-readable summary of an event.
pub fn describe(kind: &EventKind) -> String {
    match kind {
        EventKind::VideoIngested { original_name, .. } => format!("Ingested {original_name}"),
        EventKind::VideoImported { path } => format!("Imported {path}"),
        EventKind::VideoProbed {
            duration_s,
            width,
            height,
            video_codec,
        } => format!(
            "Probed: {width}x{height} {video_codec}, {}",
            duration(*duration_s)
        ),
        EventKind::VideoRejected { reason, detail } => {
            format!("Rejected ({}): {detail}", reason.as_str())
        }
        EventKind::HashQueued => "Queued for hashing".into(),
        EventKind::HashStarted { worker } => format!("Hashing on {worker}"),
        EventKind::HashProgress { worker, percent } => {
            format!("Hashing on {worker}: {percent:.0} %")
        }
        EventKind::VideoHashed { worker, frames, .. } => {
            format!("Hashed by {worker}: {frames} frames")
        }
        EventKind::VideoUnique => "No duplicate found".into(),
        EventKind::DuplicateDetected {
            existing_id,
            match_type,
        } => format!("Duplicate of video {existing_id} ({match_type:?})"),
        EventKind::DuplicateResolved { action } => format!("Duplicate resolved: {action}"),
        EventKind::VideoStored { path, .. } => format!("Stored as {path}"),
        EventKind::VideoUnorganized {
            path,
            suggested_artist: Some(artist),
        } => format!("Filed as unsorted: {path} (suggested artist: {artist})"),
        EventKind::VideoUnorganized { path, .. } => format!("Filed as unsorted: {path}"),
        EventKind::VideoTrashed { path } => format!("Moved to the trash: {path}"),
        EventKind::ArtistAdded { name, .. } => format!("Artist added: {name}"),
        EventKind::ArtistRenamed { name, old_name, .. } => {
            format!("Artist renamed: {old_name} → {name}")
        }
        EventKind::ArtistAliasesChanged { name, .. } => format!("Aliases of {name} changed"),
        EventKind::ArtistMerged {
            name, merged_name, ..
        } => format!("Artist {merged_name} merged into {name}"),
        EventKind::ArtistDeleted { name, .. } => format!("Artist deleted: {name}"),
        EventKind::WorkerConnected { worker } => format!("Hash worker {worker} connected"),
        EventKind::WorkerDisconnected { worker } => format!("Hash worker {worker} disconnected"),
        other => other.type_name(),
    }
}

/// `1:02:03` or `2:03`.
pub fn duration(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `1.2 GB`, `350 MB`, `12 KB`.
pub fn size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} KB", b / 1e3)
    }
}

/// Tailwind classes of a status badge.
pub fn status_class(status: &str) -> &'static str {
    match status {
        "STORED" => "bg-emerald-100 text-emerald-800",
        "UNORGANIZED" => "bg-amber-100 text-amber-800",
        "DUPLICATE" => "bg-violet-100 text-violet-800",
        "REJECTED" => "bg-red-100 text-red-800",
        "DISCARDED" | "REPLACED" => "bg-slate-200 text-slate-700",
        _ => "bg-sky-100 text-sky-800",
    }
}
