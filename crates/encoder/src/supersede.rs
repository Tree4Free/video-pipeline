//! Guard against stale `encode.requested` messages.
//!
//! After the analyzer re-queued an orphaned encode (`job.retry` with `orphaned: true`), the
//! old work-queue message can still be delivered later (e.g. it was nak'd while the only
//! capable encoder was offline). Encoding it would duplicate the job. Every
//! `encode.requested` the analyzer builds is recorded as `last_event_id` in the video's ingest
//! marker, so a request whose envelope id is *older* than that id has been superseded.

use serde::Deserialize;
use ulid::Ulid;
use vp_common::generated::EncodeRequestedV1;
use vp_common::paths::StorageRoot;

/// The one field of the analyzer's `work/<id>/ingest.json` that is read here. Keep in sync
/// with `crates/analyzer/src/ingest/marker.rs` (`MARKER_FILE`, `IngestMarker::last_event_id`);
/// all other fields are ignored.
#[derive(Deserialize)]
struct MarkerHead {
    #[serde(default)]
    last_event_id: Option<String>,
}

const MARKER_FILE: &str = "ingest.json";

/// `true` if the marker names a strictly newer event than `request_id`.
///
/// "Strictly greater" avoids a race with a marker that is saved late (it then holds the
/// request's own id). A missing or unreadable marker, or ids that are not ULIDs, mean
/// "proceed": the guard must never block a job on doubt.
pub(crate) fn is_superseded(
    storage: &StorageRoot,
    req: &EncodeRequestedV1,
    request_id: &str,
) -> bool {
    let video_id = req.video_id.to_string();
    let Ok(path) = storage.to_physical(&format!("work/{video_id}/{MARKER_FILE}")) else {
        return false;
    };
    let Ok(raw) = std::fs::read(path) else {
        return false;
    };
    let Ok(head) = serde_json::from_slice::<MarkerHead>(&raw) else {
        return false;
    };
    let (Some(latest), Ok(current)) = (head.last_event_id, Ulid::from_string(request_id)) else {
        return false;
    };
    Ulid::from_string(&latest).is_ok_and(|latest| latest > current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VIDEO: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    const OLD: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1A";
    const NEW: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1Z";

    fn request() -> EncodeRequestedV1 {
        serde_json::from_value(json!({
            "video_id": VIDEO,
            "profile": "av1-svt-essential",
            "path": format!("work/{VIDEO}/original.mkv"),
            "original_name": "a.mkv",
            "source_probe": {
                "container": "matroska,webm", "video_codec": "h264", "width": 1920,
                "height": 1080, "fps": 25.0, "bit_depth": 8, "hdr": "sdr",
                "duration_s": 10.0, "size_bytes": 1000, "bitrate": 800,
                "audio_streams": [], "subtitle_streams": []
            }
        }))
        .unwrap()
    }

    fn storage(marker: Option<&str>) -> (tempfile::TempDir, StorageRoot) {
        let dir = tempfile::tempdir().unwrap();
        if let Some(m) = marker {
            let work = dir.path().join("work").join(VIDEO);
            std::fs::create_dir_all(&work).unwrap();
            std::fs::write(work.join(MARKER_FILE), m).unwrap();
        }
        let root = StorageRoot::new(dir.path()).unwrap();
        (dir, root)
    }

    fn marker(last: &str) -> String {
        json!({ "video_id": VIDEO, "last_event_id": last, "other": [1, 2] }).to_string()
    }

    #[test]
    fn newer_marker_id_supersedes() {
        let (_d, s) = storage(Some(&marker(NEW)));
        assert!(is_superseded(&s, &request(), OLD));
    }

    #[test]
    fn older_or_equal_marker_id_proceeds() {
        let (_d, s) = storage(Some(&marker(OLD)));
        assert!(!is_superseded(&s, &request(), NEW));
        assert!(!is_superseded(&s, &request(), OLD));
    }

    #[test]
    fn library_path_request_is_checked_against_work_marker() {
        // v0.7: the request names a library file, but the marker still lives in `work/<id>/`.
        let mut req = request();
        req.path = "library/Artist/a.mp4".parse().unwrap();
        let (_d, s) = storage(Some(&marker(NEW)));
        assert!(is_superseded(&s, &req, OLD));
        assert!(!is_superseded(&s, &req, NEW));
    }

    #[test]
    fn missing_or_unreadable_marker_proceeds() {
        let (_d, s) = storage(None);
        assert!(!is_superseded(&s, &request(), OLD));
        let (_d, s) = storage(Some("{ not json"));
        assert!(!is_superseded(&s, &request(), OLD));
        let (_d, s) = storage(Some(&json!({ "video_id": VIDEO }).to_string()));
        assert!(!is_superseded(&s, &request(), OLD));
    }

    #[test]
    fn non_ulid_ids_proceed() {
        let (_d, s) = storage(Some(&marker("not-a-ulid")));
        assert!(!is_superseded(&s, &request(), OLD));
        let (_d, s) = storage(Some(&marker(NEW)));
        assert!(!is_superseded(&s, &request(), "nope"));
    }
}
