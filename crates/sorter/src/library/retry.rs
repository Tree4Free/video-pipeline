//! Retry of a sort reject (`vp.job.retry` with `stage: sort`, #212).
//!
//! A reject with `SORT_NO_RULE` leaves the file in `rejected/<id>/` and the marker
//! `staging/<id>/sort.json` (result `rejected`, with the original `vp.sort.requested` payload;
//! up to v0.6 the `verify.completed` payload). [`prepare_retry`] moves the file back to its
//! source path (`work/<id>/…` from v0.7, `staging/<id>/…` before) and archives the old marker as
//! `staging/<id>/sort.<command_id>.rejected.json`; the caller then runs [`super::place`] again
//! with the command id as idempotency key, which plans against the current config and artist
//! list. Nothing is deleted: the marker is renamed, the file only moves by `rename`.
//!
//! **Idempotency:** a redelivered command finds either the new marker (`source_event_id` ==
//! command id) or, if the crash happened between archiving and planning, the archived marker,
//! and continues from there.

use std::io;

use vp_common::generated::{Ulid, VideoId};
use vp_common::paths::StorageRoot;

use super::marker::{MARKER_FILE, SortMarker, SortResult, Stage};
use super::{LibraryError, PlaceSource, move_no_overwrite};

/// Why a retry command did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    /// No `sort.json` (and no archived marker for this command).
    NoMarker,
    /// The marker is not a finished sort reject (sorted, unorganized, still running).
    NotRejected,
    /// Marker written before the payload was stored; cannot be repeated.
    OldMarker,
    /// Neither the reject file nor the source file exists (e.g. already in the trash).
    FileMissing,
}

/// Result of [`prepare_retry`].
#[derive(Debug, Clone, PartialEq)]
pub enum RetryPrepared {
    /// Call [`super::place`] with this payload and the command id as event id.
    Place(Box<PlaceSource>),
    Ignored(IgnoreReason),
}

/// The payload to place again, from `request` (v0.7) or `verify` (up to v0.6).
fn source_of(marker: &SortMarker) -> Option<PlaceSource> {
    match (&marker.request, &marker.verify) {
        (Some(r), _) => Some(PlaceSource::Request(Box::new(r.clone()))),
        (None, Some(v)) => Some(PlaceSource::Verified(Box::new(v.clone()))),
        (None, None) => None,
    }
}

fn archived_name(cmd_id: &Ulid) -> String {
    format!("sort.{}.rejected.json", cmd_id.as_str())
}

/// Puts the reject file back to its source path and archives the reject marker (see module docs).
pub fn prepare_retry(
    cmd_id: &Ulid,
    video_id: &VideoId,
    storage: &StorageRoot,
) -> Result<RetryPrepared, LibraryError> {
    let dir = storage.to_physical(&format!("staging/{}", video_id.0.as_str()))?;
    let marker_err = |e: io::Error| LibraryError::Marker(e.to_string());
    let archived = dir.join(archived_name(cmd_id));

    let (marker, archive_needed) = match SortMarker::load(&dir).map_err(marker_err)? {
        // Redelivery after `place` started: nothing to prepare.
        Some(m) if m.source_event_id == cmd_id.as_str() => match source_of(&m) {
            Some(src) => return Ok(RetryPrepared::Place(Box::new(src))),
            None => return Ok(RetryPrepared::Ignored(IgnoreReason::OldMarker)),
        },
        Some(m) if matches!(m.result, SortResult::Rejected { .. }) && m.stage == Stage::Done => {
            (m, true)
        }
        Some(_) => return Ok(RetryPrepared::Ignored(IgnoreReason::NotRejected)),
        // Crash between archiving and planning: continue with the archived marker.
        None if archived.is_file() => {
            let bytes = std::fs::read(&archived)
                .map_err(|e| LibraryError::io("read archived sort marker", e))?;
            let m: SortMarker =
                serde_json::from_slice(&bytes).map_err(|e| LibraryError::Marker(e.to_string()))?;
            (m, false)
        }
        None => return Ok(RetryPrepared::Ignored(IgnoreReason::NoMarker)),
    };
    let Some(source) = source_of(&marker) else {
        return Ok(RetryPrepared::Ignored(IgnoreReason::OldMarker));
    };

    let (from, mut to) = (marker.target.clone(), marker.source_path.clone());
    if move_no_overwrite(storage, &from, &mut to)?.is_none() {
        return Ok(RetryPrepared::Ignored(IgnoreReason::FileMissing));
    }
    if to != marker.source_path {
        // Source path taken by something else: `place` would not find the file.
        return Err(LibraryError::io(
            format!("source path {} is occupied", marker.source_path),
            io::Error::from(io::ErrorKind::AlreadyExists),
        ));
    }
    if archive_needed {
        std::fs::rename(dir.join(MARKER_FILE), &archived)
            .map_err(|e| LibraryError::io("archive sort marker", e))?;
    }
    Ok(RetryPrepared::Place(Box::new(source)))
}
