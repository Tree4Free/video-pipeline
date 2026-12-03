//! Projection of the v0.7 flow (sort before encode) and of `encode_status` (#326).

use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use vp_catalog::db::videos::{self, EncodeStatus as E, VideoStatus as S};
use vp_catalog::db::{PageRequest, migrations, rejects};
use vp_catalog::naming::Naming;
use vp_catalog::projection::rebuild::rebuild;
use vp_catalog::projection::{Outcome, apply, apply_described};
use vp_common::generated::Envelope;

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const OLD: &str = "01J9QH2B4C6D8E0F1G3H5J7K9M";

struct Fx {
    conn: Connection,
    n: u64,
}

fn example(ty: &str) -> Value {
    let p = format!(
        "{}/../../schemas/examples/{ty}.v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

impl Fx {
    fn new() -> Self {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        migrations::migrate(&mut conn).unwrap();
        Self { conn, n: 0 }
    }

    fn env(&mut self, ty: &str, f: impl FnOnce(&mut Value)) -> Envelope {
        self.n += 1;
        let mut e = example(ty);
        f(&mut e["data"]);
        e["id"] = json!(format!("01JE{:022}", self.n));
        e["time"] = json!(
            (DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap()
                + Duration::seconds(self.n as i64))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        serde_json::from_value(e).unwrap()
    }

    /// Sends the event; returns its ID.
    fn send(&mut self, ty: &str, f: impl FnOnce(&mut Value)) -> String {
        let e = self.env(ty, f);
        assert_eq!(
            apply(&self.conn, &e, &Naming::default()).unwrap(),
            Outcome::Stored
        );
        e.id.to_string()
    }

    fn put(&mut self, ty: &str) -> String {
        self.send(ty, |_| {})
    }

    fn video(&self) -> videos::Video {
        videos::get_by_correlation(&self.conn, VID)
            .unwrap()
            .unwrap()
    }

    fn status(&self) -> (S, E) {
        let v = self.video();
        (v.status, v.encode_status)
    }

    fn up_to_hashed(&mut self) {
        for t in ["video.ingested", "video.probed", "video.hashed"] {
            self.put(t);
        }
    }

    fn sort_completed(&mut self) -> String {
        self.send("sort.completed", |d| {
            d.as_object_mut().unwrap().remove("replaced_video_id");
        })
    }

    /// v0.7: `HASHED → SORT_QUEUED → STORED`, no encode.
    fn stored(&mut self) {
        self.up_to_hashed();
        for t in ["video.unique", "sort.requested"] {
            self.put(t);
        }
        self.sort_completed();
    }

    fn warnings(&self, kind: &str) -> usize {
        self.video()
            .warnings
            .map(|w| w.matches(kind).count())
            .unwrap_or(0)
    }

    fn dump(&self) -> Vec<String> {
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM videos ORDER BY id")
            .unwrap();
        let cols = stmt.column_count();
        stmt.query_map([], |r| {
            Ok((0..cols)
                .map(|i| format!("{:?}", r.get_ref(i).unwrap()))
                .collect::<Vec<_>>()
                .join("|"))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
}

#[test]
fn new_flow_without_encode_ends_stored_with_encode_status_none() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.unique");
    assert_eq!(fx.status(), (S::Hashed, E::NotEncoded));
    let sort_req = fx.put("sort.requested");
    assert_eq!(fx.status(), (S::SortQueued, E::NotEncoded));
    assert_eq!(
        fx.video().status_event_id.as_deref(),
        Some(sort_req.as_str())
    );
    let done = fx.sort_completed();
    let v = fx.video();
    assert_eq!((v.status, v.encode_status), (S::Stored, E::NotEncoded));
    assert_eq!(v.status_event_id.as_deref(), Some(done.as_str()));
    assert_eq!(
        v.stored_path.as_deref(),
        Some("library/jkl/Lena Muster/Sommerlied.mp4")
    );
    assert_eq!(v.sha256_stored.as_deref().map(str::len), Some(64));
    // The result columns describe the stored file; `encode_*` stay empty.
    assert_eq!(v.result.video_codec.as_deref(), Some("h264"));
    assert_eq!(v.result.size_bytes, Some(1_843_200_000));
    assert!(v.encode.encode_profile.is_none() && v.encode.encode_seconds.is_none());
    assert!(v.encode_status_event_id.is_none());
    assert_eq!(fx.warnings("invalid"), 0);
}

#[test]
fn new_flow_with_encode_ends_done_with_result_columns() {
    let mut fx = Fx::new();
    fx.stored();
    let sched = fx.put("encode.scheduled");
    let v = fx.video();
    assert_eq!(v.encode_status, E::Queued);
    assert_eq!(v.encode_status_event_id.as_deref(), Some(sched.as_str()));
    fx.put("encode.started");
    assert_eq!(fx.status(), (S::Stored, E::Encoding));

    // The result of the encoder is not valid before `library.reencoded`.
    let before = fx.video();
    fx.put("encode.completed");
    fx.put("verify.completed");
    let v = fx.video();
    assert_eq!(v.status, S::Stored);
    assert_eq!(v.result, before.result);
    assert_eq!(v.encode, before.encode);
    assert_eq!(v.sha256_stored, before.sha256_stored);
    assert_eq!(v.stored_path, before.stored_path);

    let applied = fx.put("library.reencoded");
    let v = fx.video();
    assert_eq!((v.status, v.encode_status), (S::Stored, E::Done));
    assert_eq!(v.encode_status_event_id.as_deref(), Some(applied.as_str()));
    assert_eq!(
        v.stored_path.as_deref(),
        Some("library/jkl/Lena Muster/Sommerlied.mp4")
    );
    assert_eq!(
        v.sha256_stored.as_deref(),
        Some("da1f77a499ff6ae89142b6192addcfb858996c97168e0a00bdc03305e59dab69")
    );
    assert_eq!(v.result.video_codec.as_deref(), Some("av1"));
    assert_eq!(v.result.size_bytes, Some(402_653_184));
    assert_eq!(v.result.bit_depth, Some(10));
    assert_eq!(
        v.encode.encode_profile.as_deref(),
        Some("av1-svt-essential")
    );
    assert!(
        v.encode
            .encode_settings
            .unwrap()
            .contains("svtav1-essential")
    );
    assert!(v.encode.encode_seconds.is_some());
    assert_eq!(v.encode.encoded_on.as_deref(), Some("macmini"));
    // Saved storage: src_size_bytes - size_bytes.
    assert!(v.source.size_bytes.unwrap() > v.result.size_bytes.unwrap());
    assert_eq!(fx.warnings("invalid"), 0);
}

#[test]
fn reencoded_applied_moves_path_of_unorganized_video() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.unique");
    fx.put("sort.requested");
    fx.put("sort.unorganized");
    let v = fx.video();
    assert_eq!((v.status, v.encode_status), (S::Unorganized, E::NotEncoded));
    assert_eq!(
        v.stored_path.as_deref(),
        Some("library/_Unsortiert/Sommerlied.mp4")
    );
    assert_eq!(v.result.video_codec.as_deref(), Some("h264"));
    fx.put("encode.scheduled");
    fx.put("library.reencoded");
    assert_eq!(fx.status(), (S::Unorganized, E::Done));
}

#[test]
fn sort_unorganized_replaces_old_video() {
    let mut fx = Fx::new();
    fx.send("video.ingested", |d| d["video_id"] = json!(OLD));
    fx.conn
        .execute(
            "UPDATE videos SET status = 'STORED', stored_path = 'library/_Unsortiert/Sommerlied.mp4' \
             WHERE correlation_id = ?1",
            [OLD],
        )
        .unwrap();
    fx.up_to_hashed();
    fx.put("video.unique");
    fx.put("sort.requested");
    fx.send("sort.unorganized", |d| d["replaced_video_id"] = json!(OLD));
    let old = videos::get_by_correlation(&fx.conn, OLD).unwrap().unwrap();
    assert_eq!(old.status, S::Replaced);
    assert_eq!(fx.video().status, S::Unorganized);
}

#[test]
fn discarded_reencode_skips_and_keeps_the_library_file() {
    let mut fx = Fx::new();
    fx.stored();
    fx.put("encode.scheduled");
    let before = fx.video();
    fx.send("library.reencoded", |d| {
        *d = json!({
            "video_id": VID, "outcome": "discarded", "profile": "av1-svt-essential",
            "previous_path": "library/jkl/Lena Muster/Sommerlied.mp4",
            "reason": "VIDEO_REPLACED", "detail": "replaced meanwhile"
        });
    });
    let v = fx.video();
    assert_eq!(v.encode_status, E::Skipped);
    assert_eq!(
        v.encode_detail.as_deref(),
        Some("VIDEO_REPLACED: replaced meanwhile")
    );
    assert_eq!(v.stored_path, before.stored_path);
    assert_eq!(v.result, before.result);
    assert_eq!(v.encode, before.encode);
}

#[test]
fn encode_skipped_sets_skipped_with_detail() {
    let mut fx = Fx::new();
    fx.stored();
    fx.put("encode.scheduled");
    fx.put("encode.started");
    fx.put("encode.skipped");
    let v = fx.video();
    assert_eq!((v.status, v.encode_status), (S::Stored, E::Skipped));
    let d = v.encode_detail.unwrap();
    assert!(
        d.starts_with("NOT_SMALLER: source 1843200000 B, result 1750000000 B"),
        "{d}"
    );
}

#[test]
fn final_encode_failure_sets_failed_without_reject() {
    let mut fx = Fx::new();
    fx.stored();
    fx.put("encode.scheduled");
    fx.put("encode.started");
    // Retryable failure: unchanged.
    fx.put("encode.failed");
    assert_eq!(fx.status(), (S::Stored, E::Encoding));
    fx.send("encode.failed", |d| d["will_retry"] = json!(false));
    let v = fx.video();
    assert_eq!((v.status, v.encode_status), (S::Stored, E::Failed));
    assert!(
        v.encode_detail
            .unwrap()
            .starts_with("SvtAv1EncApp exited with code 1")
    );
    let rejects = rejects::list(&fx.conn, &Default::default(), PageRequest::default()).unwrap();
    assert_eq!(rejects.total, 0);

    // verify.failed with will_retry: false on another attempt.
    fx.put("job.retry");
    assert_eq!(fx.video().encode_status, E::Queued);
    fx.put("verify.failed");
    let v = fx.video();
    assert_eq!(v.encode_status, E::Failed);
    assert_eq!(
        v.encode_detail.as_deref().map(|d| &d[..28]),
        Some("verify failed: decode,durati")
    );
}

#[test]
fn exclude_and_include() {
    let mut fx = Fx::new();
    fx.stored();
    fx.send("encode.select", |d| d["action"] = json!("exclude"));
    assert_eq!(fx.status(), (S::Stored, E::Excluded));
    // The canceled job reports its end afterwards: no status change, no warning.
    fx.put("encode.started");
    fx.send("encode.failed", |d| d["will_retry"] = json!(false));
    assert_eq!(fx.video().encode_status, E::Excluded);
    assert_eq!(fx.warnings("invalid"), 0);
    // `queue` leaves the status alone (the analyzer answers with `encode.scheduled`).
    fx.send("encode.select", |d| d["action"] = json!("queue"));
    assert_eq!(fx.video().encode_status, E::Excluded);
    fx.send("encode.select", |d| d["action"] = json!("include"));
    assert_eq!(fx.video().encode_status, E::NotEncoded);

    // include on an encoded video returns to DONE.
    fx.put("encode.scheduled");
    fx.put("library.reencoded");
    fx.send("encode.select", |d| d["action"] = json!("exclude"));
    fx.send("encode.select", |d| d["action"] = json!("include"));
    assert_eq!(fx.video().encode_status, E::Done);
}

#[test]
fn retry_requeues_failed_and_orphaned_encodes() {
    let mut fx = Fx::new();
    fx.stored();
    fx.put("encode.scheduled");
    fx.put("encode.started");
    // Without `orphaned` an encoding video is left alone.
    fx.put("job.retry");
    assert_eq!(fx.video().encode_status, E::Encoding);
    let retry = fx.send("job.retry", |d| d["orphaned"] = json!(true));
    let v = fx.video();
    assert_eq!((v.status, v.encode_status), (S::Stored, E::Queued));
    assert_eq!(v.encode_status_event_id.as_deref(), Some(retry.as_str()));

    fx.put("encode.started");
    fx.send("encode.failed", |d| d["will_retry"] = json!(false));
    assert_eq!(fx.video().encode_status, E::Failed);
    let retry = fx.put("job.retry");
    let v = fx.video();
    assert_eq!(v.encode_status, E::Queued);
    assert_eq!(v.encode_status_event_id.as_deref(), Some(retry.as_str()));
    assert_eq!(fx.warnings("invalid"), 0);
}

#[test]
fn invalid_encode_transitions_warn_and_keep_status() {
    let mut fx = Fx::new();
    fx.stored();
    // `started` without a scheduled job.
    fx.put("encode.started");
    assert_eq!(fx.video().encode_status, E::NotEncoded);
    assert_eq!(fx.warnings("invalid_encode_transition"), 1);
    fx.put("encode.skipped");
    assert_eq!(fx.warnings("invalid_encode_transition"), 2);
    assert_eq!(fx.video().encode_status, E::NotEncoded);
    assert_eq!(fx.warnings("\"kind\":\"invalid_transition\""), 0);

    // `scheduled` for a video that is not stored yet.
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.unique");
    fx.put("sort.requested");
    fx.put("encode.scheduled");
    assert_eq!(fx.status(), (S::SortQueued, E::NotEncoded));
    assert_eq!(fx.warnings("invalid_encode_transition"), 1);
}

#[test]
fn sort_requested_from_invalid_source_warns() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("sort.requested");
    assert_eq!(fx.status().0, S::Ingested);
    assert_eq!(fx.warnings("invalid_transition"), 1);
}

#[test]
fn old_flow_rebuild_ends_stored_and_done_without_warnings() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    for t in [
        "video.unique",
        "encode.started",
        "encode.completed",
        "verify.completed",
    ] {
        fx.put(t);
    }
    assert_eq!(fx.status(), (S::Verified, E::NotEncoded));
    // Events up to v0.6 carry no v0.7 fields.
    fx.send("sort.completed", |d| {
        let o = d.as_object_mut().unwrap();
        for k in [
            "replaced_video_id",
            "remuxed",
            "sha256",
            "result",
            "warnings",
        ] {
            o.remove(k);
        }
    });
    let v = fx.video();
    assert_eq!((v.status, v.encode_status), (S::Stored, E::Done));
    assert_eq!(v.result.video_codec.as_deref(), Some("av1"));
    assert!(v.encode.encode_profile.is_some() && v.stored_path.is_some());
    assert_eq!(fx.warnings("invalid"), 0);
}

#[test]
fn old_flow_unorganized_is_done_too() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    for t in [
        "video.unique",
        "encode.started",
        "encode.completed",
        "verify.completed",
    ] {
        fx.put(t);
    }
    fx.send("sort.unorganized", |d| {
        let o = d.as_object_mut().unwrap();
        for k in [
            "replaced_video_id",
            "remuxed",
            "sha256",
            "result",
            "warnings",
        ] {
            o.remove(k);
        }
    });
    assert_eq!(fx.status(), (S::Unorganized, E::Done));
    assert_eq!(fx.warnings("invalid"), 0);
}

#[test]
fn redelivery_changes_nothing() {
    let mut fx = Fx::new();
    fx.stored();
    let e = fx.env("encode.scheduled", |_| {});
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Stored
    );
    let before = fx.dump();
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Duplicate
    );
    assert_eq!(fx.dump(), before);
}

#[test]
fn rebuild_reproduces_the_encode_flow() {
    let mut fx = Fx::new();
    fx.stored();
    fx.put("encode.scheduled");
    fx.put("encode.started");
    fx.put("encode.completed");
    fx.put("verify.completed");
    fx.put("library.reencoded");
    fx.send("encode.select", |d| d["action"] = json!("exclude"));
    fx.send("encode.select", |d| d["action"] = json!("include"));
    let before = fx.dump();
    assert_eq!(fx.video().encode_status, E::Done);
    rebuild(&mut fx.conn, &Naming::default()).unwrap();
    assert_eq!(fx.dump(), before);
}

#[test]
fn live_projection_reports_encode_status_changes() {
    let mut fx = Fx::new();
    fx.stored();
    let naming = Naming::default();
    let sched = fx.env("encode.scheduled", |_| {});
    let (_, video) = apply_described(&fx.conn, &sched, &naming).unwrap();
    let v = video.expect("video known");
    assert_eq!(
        (
            v.encode_status.as_str(),
            v.encode_status_changed,
            v.status_changed
        ),
        ("QUEUED", true, false)
    );
    // An event that keeps the encode status does not flag a change.
    let progress = fx.env("encode.started", |_| {});
    let (_, video) = apply_described(&fx.conn, &progress, &naming).unwrap();
    assert_eq!(video.unwrap().encode_status, "ENCODING");
}
