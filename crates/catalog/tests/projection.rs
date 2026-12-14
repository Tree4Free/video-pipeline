//! Projektion: Event-Typ → Zustand in `videos`, `vpdq_frames`, `rejects` (Issue #11).

use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use vp_catalog::db::videos::{self, StuckPolicy, VideoStatus as S};
use vp_catalog::db::{PageRequest, frames, migrations, rejects};
use vp_catalog::naming::Naming;
use vp_catalog::projection::rebuild::rebuild;
use vp_catalog::projection::{Outcome, apply, apply_described, project};
use vp_common::generated::{CatalogConfig, Envelope};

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

    /// Umschlag aus dem Beispiel des Typs; `f` passt `data` an.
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

    fn send(&mut self, ty: &str, f: impl FnOnce(&mut Value)) -> Outcome {
        let e = self.env(ty, f);
        apply(&self.conn, &e, &Naming::default()).unwrap()
    }

    fn put(&mut self, ty: &str) {
        self.send(ty, |_| {});
    }

    fn status(&self, id: &str) -> S {
        videos::get_by_correlation(&self.conn, id)
            .unwrap()
            .unwrap()
            .status
    }

    fn video(&self, id: &str) -> videos::Video {
        videos::get_by_correlation(&self.conn, id).unwrap().unwrap()
    }

    fn events(&self) -> i64 {
        self.conn
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    fn up_to_hashed(&mut self) {
        for t in ["video.ingested", "video.probed", "video.hashed"] {
            self.put(t);
        }
    }

    fn up_to_encoding(&mut self) {
        self.up_to_hashed();
        for t in ["video.unique", "encode.started"] {
            self.put(t);
        }
    }

    fn up_to_verified(&mut self) {
        self.up_to_encoding();
        for t in ["encode.completed", "verify.completed"] {
            self.put(t);
        }
    }

    fn old_stored(&mut self) {
        self.send("video.ingested", |d| d["video_id"] = json!(OLD));
        self.conn
            .execute("UPDATE videos SET status = 'STORED', stored_path = 'library/old.mp4' WHERE correlation_id = ?1", [OLD])
            .unwrap();
    }

    /// Alle Fachtabellen als Text, sortiert (Vergleich vor/nach Neuaufbau).
    fn dump(&self) -> Vec<Vec<String>> {
        ["videos", "vpdq_frames", "rejects"]
            .iter()
            .map(|t| {
                let mut stmt = self
                    .conn
                    .prepare(&format!("SELECT * FROM {t} ORDER BY 1, 2"))
                    .unwrap();
                let cols = stmt.column_count();
                stmt.query_map([], |r| {
                    Ok((0..cols)
                        .map(|i| match r.get_ref(i).unwrap() {
                            rusqlite::types::ValueRef::Text(t) => {
                                String::from_utf8_lossy(t).into_owned()
                            }
                            other => format!("{other:?}"),
                        })
                        .collect::<Vec<_>>()
                        .join("|"))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
            })
            .collect()
    }
}

#[test]
fn projects_video_ingested() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    let v = fx.video(VID);
    assert_eq!(v.status, S::Ingested);
    assert_eq!(v.original_name, "Lena Muster - Sommerlied.mkv");
    assert_eq!(v.origin, "manual");
    assert_eq!(v.sha256_original.len(), 64);
    assert_eq!(fx.events(), 1);
}

#[test]
fn ingest_sets_status_event_id() {
    let mut fx = Fx::new();
    let e = fx.env("video.ingested", |_| {});
    apply(&fx.conn, &e, &Naming::default()).unwrap();
    assert_eq!(
        fx.video(VID).status_event_id.as_deref(),
        Some(e.id.as_str())
    );
}

#[test]
fn projects_video_probed() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.probed");
    let v = fx.video(VID);
    assert_eq!(v.status, S::Probed);
    assert_eq!(v.source.video_codec.as_deref(), Some("hevc"));
    assert_eq!(v.source.height, Some(2160));
    assert_eq!(v.src_hdr.as_deref(), Some("hdr10"));
    assert!(v.source.audio_codecs.as_deref().unwrap().contains("ac3"));
    assert!(v.duration_s.unwrap() > 900.0);
}

fn probed_rates(f: impl FnOnce(&mut serde_json::Value)) -> videos::MediaInfo {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.send("video.probed", |d| f(&mut d["probe"]));
    fx.video(VID).source
}

#[test]
fn projects_source_audio_and_video_bitrate() {
    // Example: one 6 ch / 448 kbit audio stream, total 16.16 Mbit.
    let m = probed_rates(|_| {});
    assert_eq!(m.audio_channels, Some(6));
    assert_eq!(m.audio_bitrate, Some(448_000));
    assert_eq!(m.video_bitrate, Some(15_712_000));

    // Two audio streams: the best one (most channels) wins; total 5 Mbit.
    let m = probed_rates(|p| {
        p["bitrate"] = json!(5_000_000);
        p["audio_streams"] = json!([
            {"codec": "aac", "channels": 2, "bitrate": 128_000},
            {"codec": "ac3", "channels": 6, "bitrate": 384_000},
        ]);
    });
    assert_eq!(m.audio_channels, Some(6));
    assert_eq!(m.audio_bitrate, Some(384_000));
    assert_eq!(m.video_bitrate, Some(4_488_000));

    // No audio: NULL audio fields, video bit rate = total.
    let m = probed_rates(|p| p["audio_streams"] = json!([]));
    assert_eq!(m.audio_channels, None);
    assert_eq!(m.audio_bitrate, None);
    assert_eq!(m.video_bitrate, Some(16_160_000));

    // No total bit rate: no video bit rate, audio fields stay.
    let m = probed_rates(|p| {
        p.as_object_mut().unwrap().remove("bitrate");
    });
    assert_eq!(m.video_bitrate, None);
    assert_eq!(m.audio_channels, Some(6));
}

#[test]
fn projects_hash_requested() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.probed");
    fx.put("hash.requested");
    assert_eq!(fx.status(VID), S::HashQueued);
}

#[test]
fn projects_video_hashed() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    assert_eq!(fx.status(VID), S::Hashed);
    let id = fx.video(VID).id;
    assert_eq!(frames::count_for_video(&fx.conn, id).unwrap(), 3);
}

#[test]
fn hashed_without_hash_requested() {
    // Operation: hash.requested lives in VP_HASH and never reaches the catalog.
    let mut fx = Fx::new();
    fx.up_to_hashed();
    assert_eq!(fx.status(VID), S::Hashed);
    let v = fx.video(VID);
    assert_eq!(v.warnings, None);
    assert_eq!(frames::count_for_video(&fx.conn, v.id).unwrap(), 3);
}

#[test]
fn chunked_hashes_complete_from_probed() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.probed");
    let id = fx.video(VID).id;
    let frame = |n: i64| {
        json!({"frame_number": n, "timestamp_s": n as f64, "quality": 90,
        "pdq_hash": "0f".repeat(32)})
    };
    fx.send("video.hashed", |d| {
        d["frames"] = json!([frame(0), frame(1)]);
        d["chunk"] = json!({"index": 0, "count": 2});
    });
    assert_eq!(fx.status(VID), S::Probed);
    assert_eq!(frames::count_for_video(&fx.conn, id).unwrap(), 2);
    fx.send("video.hashed", |d| {
        d["frames"] = json!([frame(2)]);
        d["chunk"] = json!({"index": 1, "count": 2});
    });
    assert_eq!(fx.status(VID), S::Hashed);
    assert_eq!(frames::count_for_video(&fx.conn, id).unwrap(), 3);
    assert_no_transition_warning(&fx);
}

#[test]
fn hashed_from_ingested_still_warns() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.hashed");
    let v = fx.video(VID);
    assert_eq!(v.status, S::Ingested);
    let w: Value = serde_json::from_str(v.warnings.as_deref().unwrap()).unwrap();
    assert_eq!(w[0]["kind"], "invalid_transition");
    assert_eq!(frames::count_for_video(&fx.conn, v.id).unwrap(), 0);
}

#[test]
fn chunked_hashes_complete_on_last_chunk() {
    let mut fx = Fx::new();
    for t in ["video.ingested", "video.probed", "hash.requested"] {
        fx.put(t);
    }
    let id = fx.video(VID).id;
    let frame = |n: i64| {
        json!({"frame_number": n, "timestamp_s": n as f64, "quality": 90,
        "pdq_hash": "0f".repeat(32)})
    };
    fx.send("video.hashed", |d| {
        d["frames"] = json!([frame(0), frame(1)]);
        d["chunk"] = json!({"index": 0, "count": 2});
    });
    assert_eq!(fx.status(VID), S::HashQueued);
    assert_eq!(frames::count_for_video(&fx.conn, id).unwrap(), 2);
    fx.send("video.hashed", |d| {
        d["frames"] = json!([frame(2)]);
        d["chunk"] = json!({"index": 1, "count": 2});
    });
    assert_eq!(fx.status(VID), S::Hashed);
    assert_eq!(frames::count_for_video(&fx.conn, id).unwrap(), 3);
}

#[test]
fn projects_video_duplicate_detected() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.duplicate_detected");
    assert_eq!(fx.status(VID), S::Duplicate);
}

#[test]
fn projects_duplicate_resolve_all_actions() {
    for (action, expected) in [
        ("discard", S::Discarded),
        // v0.7: the video stays DUPLICATE until `sort.requested`.
        ("replace", S::Duplicate),
        ("not_duplicate", S::Duplicate),
        ("defer", S::Duplicate),
    ] {
        let mut fx = Fx::new();
        fx.up_to_hashed();
        fx.put("video.duplicate_detected");
        fx.send("duplicate.resolve", |d| d["action"] = json!(action));
        assert_eq!(fx.status(VID), expected, "{action}");
    }
}

#[test]
fn projects_encode_requested_started_completed() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.unique");
    // Flow up to v0.6 on rebuild: `video.unique` no longer queues the encode.
    assert_eq!(fx.status(VID), S::Hashed);
    fx.put("encode.started");
    assert_eq!(fx.status(VID), S::Encoding);
    fx.put("encode.completed");
    let v = fx.video(VID);
    assert_eq!(v.status, S::Encoding);
    assert_eq!(
        v.encode.encode_profile.as_deref(),
        Some("av1-svt-essential")
    );
    assert_eq!(v.encode.encode_seconds, Some(731.4));
    assert_eq!(v.encode.encoded_on.as_deref(), Some("macmini"));
    assert!(
        v.encode
            .encode_settings
            .unwrap()
            .contains("svtav1-essential")
    );
}

#[test]
fn projects_encode_failed() {
    let mut fx = Fx::new();
    fx.up_to_encoding();
    fx.put("encode.failed");
    assert_eq!(fx.status(VID), S::Encoding);
}

#[test]
fn projects_verify_completed() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    let v = fx.video(VID);
    assert_eq!(v.status, S::Verified);
    assert_eq!(v.result.video_codec.as_deref(), Some("av1"));
    assert_eq!(v.sha256_stored.as_deref().map(str::len), Some(64));
    assert!(v.stored_path.is_none());
}

#[test]
fn projects_verify_failed() {
    let mut fx = Fx::new();
    fx.up_to_encoding();
    fx.put("verify.failed");
    assert_eq!(fx.status(VID), S::Encoding);
}

#[test]
fn projects_sort_completed_without_replacement() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.send("sort.completed", |d| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    let v = fx.video(VID);
    assert_eq!(v.status, S::Stored);
    assert_eq!(
        v.stored_path.as_deref(),
        Some("library/jkl/Lena Muster/Sommerlied.mp4")
    );
}

#[test]
fn projects_sort_completed_with_replacement() {
    let mut fx = Fx::new();
    fx.old_stored();
    fx.up_to_verified();
    fx.put("sort.completed");
    let new = fx.video(VID);
    let old = fx.video(OLD);
    assert_eq!(new.status, S::Stored);
    assert_eq!(old.status, S::Replaced);
    assert_eq!(old.replaced_by, Some(new.id));
}

#[test]
fn replaced_video_carries_sort_completed_event_id() {
    let mut fx = Fx::new();
    fx.old_stored();
    fx.up_to_verified();
    let e = fx.env("sort.completed", |_| {});
    apply(&fx.conn, &e, &Naming::default()).unwrap();
    assert_eq!(fx.video(OLD).status, S::Replaced);
    assert_eq!(
        fx.video(OLD).status_event_id.as_deref(),
        Some(e.id.as_str())
    );
    assert_eq!(
        fx.video(VID).status_event_id.as_deref(),
        Some(e.id.as_str())
    );
}

#[test]
fn projects_sort_unorganized() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.put("sort.unorganized");
    assert_eq!(fx.status(VID), S::Unorganized);
    fx.send("sort.completed", |d| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    assert_eq!(fx.status(VID), S::Stored);
}

#[test]
fn projects_video_rejected_with_video() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.rejected");
    assert_eq!(fx.status(VID), S::Rejected);
    let list = rejects::list(&fx.conn, &Default::default(), PageRequest::default()).unwrap();
    assert_eq!(list.total, 1);
    assert_eq!(list.items[0].reason_code, "NO_VIDEO_STREAM");
    assert_eq!(list.items[0].video_id, Some(fx.video(VID).id));
}

#[test]
fn projects_sorter_reject_sort_no_rule_with_file_path() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.send("video.rejected", |d| {
        d["service"] = json!("sorter");
        d["reason"] = json!("SORT_NO_RULE");
        d["path"] = json!(format!("rejected/{VID}/out.mp4"));
    });
    assert_eq!(fx.status(VID), S::Rejected);
    let list = rejects::list(&fx.conn, &Default::default(), PageRequest::default()).unwrap();
    assert_eq!(list.total, 1);
    assert_eq!(list.items[0].reason_code, "SORT_NO_RULE");
    assert_eq!(list.items[0].file_path, format!("rejected/{VID}/out.mp4"));
    assert_eq!(list.items[0].video_id, Some(fx.video(VID).id));
}

#[test]
fn projects_video_rejected_without_video() {
    let mut fx = Fx::new();
    fx.put("video.rejected");
    let list = rejects::list(&fx.conn, &Default::default(), PageRequest::default()).unwrap();
    assert_eq!(list.total, 1);
    assert_eq!(list.items[0].video_id, None);
    assert!(videos::get_by_correlation(&fx.conn, VID).unwrap().is_none());
}

#[test]
fn job_retry_after_encode_reject_queues_and_marks_reject_retried() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.send("video.rejected", |d| {
        d["service"] = json!("encoder");
        d["reason"] = json!("ENCODE_FAILED");
    });
    assert_eq!(fx.status(VID), S::Rejected);
    let open = |fx: &Fx, f: rejects::ResolvedFilter| {
        let filter = rejects::RejectFilter {
            resolved: f,
            ..Default::default()
        };
        rejects::list(&fx.conn, &filter, PageRequest::default())
            .unwrap()
            .total
    };
    assert_eq!(open(&fx, rejects::ResolvedFilter::Open), 1);

    let retry = fx.env("job.retry", |d| d["stage"] = json!("encode"));
    apply(&fx.conn, &retry, &Naming::default()).unwrap();
    assert_eq!(fx.status(VID), S::EncodeQueued);
    assert_eq!(open(&fx, rejects::ResolvedFilter::Open), 0);
    assert_eq!(open(&fx, rejects::ResolvedFilter::Retried), 1);

    // Double delivery and a second retry (new id) change nothing.
    assert!(matches!(
        apply(&fx.conn, &retry, &Naming::default()).unwrap(),
        Outcome::Duplicate
    ));
    fx.send("job.retry", |d| d["stage"] = json!("encode"));
    assert_eq!(fx.status(VID), S::EncodeQueued);
    assert_eq!(open(&fx, rejects::ResolvedFilter::Retried), 1);
    // The queued video then runs to STORED without a warning.
    for t in ["encode.started", "encode.completed", "verify.completed"] {
        fx.put(t);
    }
    fx.put("sort.completed");
    assert_eq!(fx.status(VID), S::Stored);
    assert_no_transition_warning(&fx);
}

#[test]
fn job_retry_sets_status_event_id_and_keep_does_not_touch_it() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.send("video.rejected", |d| {
        d["service"] = json!("encoder");
        d["reason"] = json!("ENCODE_FAILED");
    });
    let rejected_id = fx.video(VID).status_event_id.clone();
    let retry = fx.env("job.retry", |d| d["stage"] = json!("encode"));
    apply(&fx.conn, &retry, &Naming::default()).unwrap();
    let v = fx.video(VID);
    assert_eq!(v.status, S::EncodeQueued);
    assert_eq!(v.status_event_id.as_deref(), Some(retry.id.as_str()));
    assert_ne!(v.status_event_id, rejected_id);

    // The query reports the same id.
    let req = serde_json::from_value(json!({ "video_id": VID })).unwrap();
    let r = vp_catalog::queries::video_get(&fx.conn, &req).unwrap();
    assert_eq!(
        serde_json::to_value(&r).unwrap()["status_event_id"],
        json!(&*retry.id)
    );

    // Redelivery, a second retry (new id) and encode.requested (already ENCODE_QUEUED) keep it.
    apply(&fx.conn, &retry, &Naming::default()).unwrap();
    fx.send("job.retry", |d| d["stage"] = json!("encode"));
    fx.put("encode.requested");
    let v = fx.video(VID);
    assert_eq!(v.status, S::EncodeQueued);
    assert_eq!(v.status_event_id.as_deref(), Some(retry.id.as_str()));

    // A real status change takes the new event id.
    let started = fx.env("encode.started", |_| {});
    apply(&fx.conn, &started, &Naming::default()).unwrap();
    assert_eq!(
        fx.video(VID).status_event_id.as_deref(),
        Some(started.id.as_str())
    );
}

#[test]
fn retry_rejected_by_analyzer_returns_to_rejected() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.send("video.rejected", |d| {
        d["service"] = json!("encoder");
        d["reason"] = json!("ENCODE_FAILED");
    });
    let before = transition_warnings(&fx);
    fx.send("job.retry", |d| d["stage"] = json!("encode"));
    assert_eq!(fx.status(VID), S::EncodeQueued);
    fx.send("video.rejected", |d| {
        d["service"] = json!("analyzer");
        d["reason"] = json!("ENCODE_FAILED");
    });
    assert_eq!(fx.status(VID), S::Rejected);
    let count = |f: rejects::ResolvedFilter| {
        let filter = rejects::RejectFilter {
            resolved: f,
            ..Default::default()
        };
        rejects::list(&fx.conn, &filter, PageRequest::default())
            .unwrap()
            .total
    };
    assert_eq!(count(rejects::ResolvedFilter::Retried), 1);
    assert_eq!(count(rejects::ResolvedFilter::Open), 1);
    assert_eq!(transition_warnings(&fx), before);
}

fn count_rejects(fx: &Fx, f: rejects::ResolvedFilter) -> u64 {
    let filter = rejects::RejectFilter {
        resolved: f,
        ..Default::default()
    };
    rejects::list(&fx.conn, &filter, PageRequest::default())
        .unwrap()
        .total as u64
}

#[test]
fn probe_retry_after_analyzer_reject_runs_to_stored_without_warnings() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.send("video.rejected", |d| {
        d["service"] = json!("analyzer");
        d["reason"] = json!("TOO_SHORT");
    });
    assert_eq!(fx.status(VID), S::Rejected);
    fx.send("job.retry", |d| d["stage"] = json!("probe"));
    assert_eq!(fx.status(VID), S::Ingested);
    assert_eq!(count_rejects(&fx, rejects::ResolvedFilter::Open), 0);
    assert_eq!(count_rejects(&fx, rejects::ResolvedFilter::Retried), 1);
    for t in [
        "video.probed",
        "video.hashed",
        "video.unique",
        "sort.requested",
    ] {
        fx.put(t);
    }
    fx.put("sort.completed");
    assert_eq!(fx.status(VID), S::Stored);
    assert_no_transition_warning(&fx);
}

#[test]
fn probe_retry_with_unchanged_rule_rejects_again() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    let reject = |fx: &mut Fx| {
        fx.send("video.rejected", |d| {
            d["service"] = json!("analyzer");
            d["reason"] = json!("TOO_SHORT");
        });
    };
    reject(&mut fx);
    fx.send("job.retry", |d| d["stage"] = json!("probe"));
    reject(&mut fx);
    assert_eq!(fx.status(VID), S::Rejected);
    assert_eq!(count_rejects(&fx, rejects::ResolvedFilter::Open), 1);
    assert_eq!(count_rejects(&fx, rejects::ResolvedFilter::Retried), 1);
    assert_no_transition_warning(&fx);
}

#[test]
fn hash_retry_after_hash_reject_goes_back_to_probed() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.probed");
    fx.send("video.rejected", |d| {
        d["service"] = json!("hash-worker");
        d["reason"] = json!("HASH_FAILED");
    });
    let retry = fx.env("job.retry", |d| d["stage"] = json!("hash"));
    apply(&fx.conn, &retry, &Naming::default()).unwrap();
    assert_eq!(fx.status(VID), S::Probed);
    assert_eq!(count_rejects(&fx, rejects::ResolvedFilter::Retried), 1);
    // Redelivery changes nothing.
    assert!(matches!(
        apply(&fx.conn, &retry, &Naming::default()).unwrap(),
        Outcome::Duplicate
    ));
    fx.put("video.hashed");
    assert_eq!(fx.status(VID), S::Hashed);
    assert_no_transition_warning(&fx);
}

#[test]
fn resolve_rejected_by_analyzer() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.duplicate_detected");
    fx.send("duplicate.resolve", |d| d["action"] = json!("replace"));
    assert_eq!(fx.status(VID), S::Duplicate);
    fx.send("video.rejected", |d| {
        d["service"] = json!("analyzer");
        d["reason"] = json!("ENCODE_FAILED");
    });
    assert_eq!(fx.status(VID), S::Rejected);
    assert_no_transition_warning(&fx);
}

/// Number of `invalid_transition` warnings (fixture payloads add unrelated ones).
fn transition_warnings(fx: &Fx) -> usize {
    fx.video(VID)
        .warnings
        .map(|w| w.matches("invalid_transition").count())
        .unwrap_or(0)
}

fn assert_no_transition_warning(fx: &Fx) {
    assert_eq!(transition_warnings(fx), 0, "{:?}", fx.video(VID).warnings);
}

#[test]
fn unique_path_to_stored_without_warnings() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    for t in [
        "video.unique",
        "encode.started",
        "encode.completed",
        "verify.completed",
        "sort.completed",
    ] {
        fx.put(t);
    }
    assert_eq!(fx.status(VID), S::Stored);
    assert_no_transition_warning(&fx);
}

#[test]
fn job_retry_does_not_warn() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.send("job.retry", |d| d["stage"] = json!("encode"));
    assert_eq!(fx.status(VID), S::Hashed);
    fx.put("video.unique");
    fx.put("encode.started");
    fx.send("job.retry", |d| d["stage"] = json!("encode"));
    assert_eq!(fx.status(VID), S::Encoding);
    assert_no_transition_warning(&fx);
}

#[test]
fn encode_started_from_hashed_is_the_old_flow_and_does_not_warn() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("encode.started");
    assert_eq!(fx.status(VID), S::Encoding);
    assert_no_transition_warning(&fx);
}

#[test]
fn encode_started_from_probed_still_warns() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.probed");
    fx.put("encode.started");
    assert_eq!(fx.status(VID), S::Probed);
    assert!(transition_warnings(&fx) > 0);
}

#[test]
fn sort_retry_after_sort_reject_stores_video_and_marks_reject_retried() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    let reject = |d: &mut Value| {
        d["service"] = json!("sorter");
        d["reason"] = json!("SORT_NO_RULE");
        d["path"] = json!(format!("rejected/{VID}/out.mp4"));
    };
    fx.send("video.rejected", reject);
    let count = |fx: &Fx, f: rejects::ResolvedFilter| {
        let filter = rejects::RejectFilter {
            resolved: f,
            ..Default::default()
        };
        rejects::list(&fx.conn, &filter, PageRequest::default())
            .unwrap()
            .total
    };
    assert_eq!(count(&fx, rejects::ResolvedFilter::Open), 1);

    // A retry that is rejected again: a new open reject, the old one is RETRIED.
    fx.send("video.rejected", reject);
    assert_eq!(fx.status(VID), S::Rejected);
    assert_eq!(count(&fx, rejects::ResolvedFilter::Open), 1);
    assert_eq!(count(&fx, rejects::ResolvedFilter::Retried), 1);

    // A retry that sorts: the video is STORED and nothing stays open.
    fx.send("sort.completed", |d| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    assert_eq!(fx.status(VID), S::Stored);
    assert_eq!(count(&fx, rejects::ResolvedFilter::Open), 0);
    assert_eq!(count(&fx, rejects::ResolvedFilter::Retried), 2);
}

#[test]
fn sort_retry_into_unorganized_marks_reject_retried() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.send("video.rejected", |d| {
        d["service"] = json!("sorter");
        d["reason"] = json!("SORT_NO_RULE");
    });
    fx.put("sort.unorganized");
    assert_eq!(fx.status(VID), S::Unorganized);
    let filter = rejects::RejectFilter {
        resolved: rejects::ResolvedFilter::Open,
        ..Default::default()
    };
    let open = rejects::list(&fx.conn, &filter, PageRequest::default()).unwrap();
    assert_eq!(open.total, 0);
}

#[test]
fn full_lifecycle_to_stored() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.probed");
    fx.put("video.hashed");
    fx.put("video.unique");
    fx.put("encode.started");
    fx.put("encode.completed");
    fx.put("verify.completed");
    fx.send("sort.completed", |d| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    let v = fx.video(VID);
    assert_eq!(v.status, S::Stored);
    assert!(v.stored_path.is_some() && v.sha256_stored.is_some());
    assert!(
        v.source.width.is_some() && v.result.width.is_some() && v.encode.encode_profile.is_some()
    );
}

#[test]
fn duplicate_replace_path() {
    let mut fx = Fx::new();
    fx.old_stored();
    fx.up_to_hashed();
    fx.put("video.duplicate_detected");
    fx.put("duplicate.resolve"); // replace
    assert_eq!(fx.status(VID), S::Duplicate);
    fx.put("encode.started");
    fx.put("encode.completed");
    fx.put("verify.completed");
    fx.put("sort.completed");
    assert_eq!(fx.status(VID), S::Stored);
    assert_eq!(fx.status(OLD), S::Replaced);
}

#[test]
fn duplicate_discard_path() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.duplicate_detected");
    fx.send("duplicate.resolve", |d| d["action"] = json!("discard"));
    assert_eq!(fx.status(VID), S::Discarded);
}

#[test]
fn duplicate_not_duplicate_path() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("video.duplicate_detected");
    fx.send("duplicate.resolve", |d| {
        d["action"] = json!("not_duplicate")
    });
    assert_eq!(fx.status(VID), S::Duplicate);
    for t in ["encode.started", "encode.completed", "verify.completed"] {
        fx.put(t);
    }
    fx.put("sort.completed");
    assert_eq!(fx.status(VID), S::Stored);
    assert_no_transition_warning(&fx);
}

#[test]
fn invalid_transition_keeps_status_and_warns() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.probed");
    fx.put("verify.completed");
    let v = fx.video(VID);
    assert_eq!(v.status, S::Probed);
    let w: Value = serde_json::from_str(v.warnings.as_deref().unwrap()).unwrap();
    assert_eq!(w[0]["kind"], "invalid_transition");
    assert_eq!(w[0]["from"], "PROBED");
    assert_eq!(w[0]["to"], "VERIFIED");
    assert_eq!(fx.events(), 3);
}

#[test]
fn duplicate_delivery_is_noop() {
    let mut fx = Fx::new();
    let e = fx.env("video.ingested", |_| {});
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
    assert_eq!(fx.events(), 1);
}

#[test]
fn unknown_type_is_stored_only() {
    let mut fx = Fx::new();
    let mut e = example("video.ingested");
    e["id"] = json!("01JE00000000000000000000ZZ");
    e["type"] = json!("something.new");
    let env: Envelope = serde_json::from_value(e).unwrap();
    assert_eq!(
        apply(&fx.conn, &env, &Naming::default()).unwrap(),
        Outcome::Stored
    );
    assert_eq!(fx.events(), 1);
    assert!(videos::get_by_correlation(&fx.conn, VID).unwrap().is_none());
    let _ = &mut fx;
}

#[test]
fn invalid_payload_is_stored_only() {
    let mut fx = Fx::new();
    fx.send("video.ingested", |d| d["sha256"] = json!("nothex"));
    assert_eq!(fx.events(), 1);
    assert!(videos::get_by_correlation(&fx.conn, VID).unwrap().is_none());
}

#[test]
fn rebuild_reproduces_tables() {
    let mut fx = Fx::new();
    fx.send("video.ingested", |d| d["video_id"] = json!(OLD));
    fx.up_to_hashed();
    fx.put("video.duplicate_detected");
    fx.put("duplicate.resolve");
    fx.put("encode.started");
    fx.put("encode.completed");
    fx.put("verify.completed");
    fx.put("video.rejected"); // nach VERIFIED möglich -> REJECTED
    fx.put("hash.requested");
    let before = fx.dump();
    assert!(before.iter().all(|t| !t.is_empty()));
    let stats = rebuild(&mut fx.conn, &Naming::default()).unwrap();
    assert_eq!(stats.events as i64, fx.events());
    let after = fx.dump();
    for (b, a) in before.iter().zip(&after) {
        for (b, a) in b.iter().zip(a) {
            let (b, a): (Vec<_>, Vec<_>) = (b.split('|').collect(), a.split('|').collect());
            for (i, (x, y)) in b.iter().zip(&a).enumerate() {
                assert_eq!(x, y, "column {i}");
            }
        }
    }
    for (b, a) in before.iter().zip(&after) {
        assert_eq!(b.len(), a.len());
    }
    assert_eq!(after, before);
    // erneuter Lauf ändert nichts
    rebuild(&mut fx.conn, &Naming::default()).unwrap();
    assert_eq!(fx.dump(), before);
}

#[test]
fn project_does_not_store() {
    let mut fx = Fx::new();
    let e = fx.env("video.ingested", |_| {});
    project(&fx.conn, &e, &Naming::default()).unwrap();
    assert_eq!(fx.events(), 0);
    assert_eq!(fx.status(VID), S::Ingested);
}

fn stalled_fixture(status: S, last_event: &str) -> (Fx, videos::Video) {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.conn
        .execute("UPDATE events SET time = ?1", [last_event])
        .unwrap();
    fx.conn
        .execute("UPDATE videos SET status = ?1", [status.as_str()])
        .unwrap();
    let v = fx.video(VID);
    (fx, v)
}

fn cfg_ignoring(states: &[&str]) -> CatalogConfig {
    serde_json::from_value(json!({"stuck_jobs": {"default_timeout_s": 3600,
        "ignored_states": states}}))
    .unwrap()
}

#[test]
fn stalled_query() {
    let now: DateTime<Utc> = "2026-11-25T12:00:00Z".parse().unwrap();
    let policy = StuckPolicy::default();
    let ago =
        |s: i64| (now - Duration::seconds(s)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let check = |status: S, age: i64, policy: &StuckPolicy| {
        let (fx, v) = stalled_fixture(status, &ago(age));
        let a = videos::is_stalled(&fx.conn, &v, now, policy).unwrap();
        let n = videos::count_stalled(&fx.conn, now, policy).unwrap();
        let page = videos::stalled(&fx.conn, now, policy, PageRequest::default()).unwrap();
        assert_eq!(a, n == 1);
        assert_eq!(page.items.len() as u64, n);
        a
    };
    // A video queued by `video.unique` (#245) waits in VP_ENCODE: not stalled by default.
    assert!(!check(S::EncodeQueued, 10_000_000, &policy));
    // PROBED stands in for HASH_QUEUED, which is ignored by default.
    assert!(!check(S::Probed, 10_000_000, &policy));
    assert!(check(
        S::HashQueued,
        3601,
        &StuckPolicy::from_config(&cfg_ignoring(&[]))
    ));
    assert!(check(
        S::Probed,
        3601,
        &StuckPolicy::from_config(&cfg_ignoring(&[]))
    ));
    assert!(!check(
        S::Probed,
        3599,
        &StuckPolicy::from_config(&cfg_ignoring(&[]))
    ));
    assert!(!check(S::Encoding, 86_000, &policy));
    assert!(check(S::Encoding, 86_401, &policy));
    assert!(!check(S::EncodeQueued, 10_000_000, &policy));
    assert!(!check(S::Duplicate, 10_000_000, &policy));
    assert!(!check(S::Unorganized, 10_000_000, &policy));
    assert!(!check(S::Stored, 10_000_000, &policy));
    // Policy aus Konfiguration
    let cfg: CatalogConfig = serde_json::from_value(json!({
        "stuck_jobs": {"default_timeout_s": 60, "ignored_states": ["PROBED"],
                       "state_timeouts_s": {"HASHED": 10}}
    }))
    .unwrap();
    let custom = StuckPolicy::from_config(&cfg);
    assert!(!check(S::Probed, 10_000, &custom));
    assert!(check(S::Hashed, 11, &custom));
    assert!(check(S::HashQueued, 61, &custom));
    assert!(!check(S::HashQueued, 59, &custom));
    // PROBED inherits HASH_QUEUED timeouts; an own PROBED value wins.
    let inherit: CatalogConfig = serde_json::from_value(json!({
        "stuck_jobs": {"default_timeout_s": 1000, "ignored_states": [],
                       "state_timeouts_s": {"HASH_QUEUED": 10}}
    }))
    .unwrap();
    let inherit = StuckPolicy::from_config(&inherit);
    assert!(check(S::Probed, 11, &inherit));
    assert!(!check(S::Probed, 9, &inherit));
    let own: CatalogConfig = serde_json::from_value(json!({
        "stuck_jobs": {"default_timeout_s": 1000, "ignored_states": [],
                       "state_timeouts_s": {"HASH_QUEUED": 10, "PROBED": 500}}
    }))
    .unwrap();
    let own = StuckPolicy::from_config(&own);
    assert!(!check(S::Probed, 100, &own));
    assert!(check(S::Probed, 501, &own));
    // Frisches Event in einem Zwischenzustand
    assert!(!check(S::Verified, 1, &policy));
}

// ───────────────────────────── Künstler entfernen / Aliasse ─────────────────────────────

fn artist_aliases(fx: &Fx, name: &str) -> Vec<String> {
    use vp_catalog::db::artists;
    let a = artists::get_by_name(&fx.conn, name).unwrap().unwrap();
    artists::aliases(&fx.conn, a.id).unwrap()
}

#[test]
fn alias_added_and_removed_are_idempotent() {
    use vp_catalog::db::artists;
    let mut fx = Fx::new();
    fx.put("artist.added");
    let name = "Lena Muster";
    assert!(artists::get_by_name(&fx.conn, name).unwrap().is_some());

    // Same event delivered twice: second apply is a duplicate no-op.
    let e = fx.env("artist.alias_added", |_| {});
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Stored
    );
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Duplicate
    );
    assert_eq!(artist_aliases(&fx, name), ["l muster"]);
    // Re-delivery under a new event id changes nothing either.
    fx.send("artist.alias_added", |_| {});
    assert_eq!(artist_aliases(&fx, name), ["l muster"]);

    let e = fx.env("artist.alias_removed", |d| {
        d["alias_key"] = json!("l muster")
    });
    apply(&fx.conn, &e, &Naming::default()).unwrap();
    apply(&fx.conn, &e, &Naming::default()).unwrap();
    fx.send("artist.alias_removed", |d| {
        d["alias_key"] = json!("l muster")
    });
    assert!(artist_aliases(&fx, name).is_empty());
}

#[test]
fn alias_events_for_unknown_artist_or_foreign_alias_are_ignored() {
    use vp_catalog::db::artists::{self, NewArtist};
    let mut fx = Fx::new();
    // Unknown artist: nothing to do, event is stored.
    fx.put("artist.alias_added");
    fx.put("artist.alias_removed");
    assert!(artists::list(&fx.conn).unwrap().is_empty());

    // Alias key owned by another artist is not stolen or removed.
    fx.put("artist.added");
    let other = artists::insert(
        &fx.conn,
        &NewArtist {
            name: "Bob".into(),
            match_key: "bob".into(),
            source: "manual".into(),
            created_at: "t".into(),
        },
    )
    .unwrap();
    artists::add_alias(&fx.conn, "l muster", other).unwrap();
    fx.put("artist.alias_added");
    fx.put("artist.alias_removed");
    assert_eq!(artists::aliases(&fx.conn, other).unwrap(), ["l muster"]);
}

#[test]
fn artist_removed_is_idempotent_and_skips_artists_with_videos() {
    use vp_catalog::db::sort_info::{self, SortInfo};
    use vp_catalog::db::{artists, videos::NewVideo};
    let mut fx = Fx::new();
    fx.put("artist.added");
    let id = artists::get_by_name(&fx.conn, "Lena Muster")
        .unwrap()
        .unwrap()
        .id;
    let v = videos::insert(
        &fx.conn,
        &NewVideo {
            correlation_id: "c1".into(),
            original_name: "a.mkv".into(),
            origin: "manual".into(),
            origin_ref: None,
            status: S::Stored,
            sha256_original: "a".repeat(64),
            created_at: "t".into(),
        },
    )
    .unwrap();
    sort_info::upsert(
        &fx.conn,
        &SortInfo {
            video_id: v,
            artist_id: Some(id),
            title: "t".into(),
            rule: "manual".into(),
            suggested_artist_id: None,
        },
    )
    .unwrap();
    fx.put("artist.removed");
    assert!(
        artists::get(&fx.conn, id).unwrap().is_some(),
        "artist with videos is kept"
    );

    sort_info::upsert(
        &fx.conn,
        &SortInfo {
            video_id: v,
            artist_id: None,
            title: "t".into(),
            rule: "manual".into(),
            suggested_artist_id: Some(id),
        },
    )
    .unwrap();
    let e = fx.env("artist.removed", |_| {});
    apply(&fx.conn, &e, &Naming::default()).unwrap();
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Duplicate
    );
    fx.put("artist.removed");
    assert!(artists::get(&fx.conn, id).unwrap().is_none());
}

#[test]
fn apply_described_reports_the_video_and_status_changes() {
    let mut fx = Fx::new();
    let naming = Naming::default();
    let short = |e: &Envelope, fx: &Fx| apply_described(&fx.conn, e, &naming).unwrap();

    let e = fx.env("video.ingested", |_| {});
    let (outcome, video) = short(&e, &fx);
    assert_eq!(outcome, Outcome::Stored);
    let v = video.expect("video known after ingest");
    assert_eq!((v.status.as_str(), v.status_changed), ("INGESTED", true));
    assert_eq!(
        (v.encode_status.as_str(), v.encode_status_changed),
        ("NONE", true),
        "a new video counts as changed"
    );

    // Duplicate delivery: nothing stored, nothing to announce.
    assert_eq!(short(&e, &fx), (Outcome::Duplicate, None));

    let probed = fx.env("video.probed", |_| {});
    let (_, video) = short(&probed, &fx);
    let v2 = video.unwrap();
    assert_eq!(
        (v2.id, v2.status.as_str(), v2.status_changed),
        (v.id, "PROBED", true)
    );

    // `encode.failed` keeps the status of a known video.
    fx.put("video.hashed");
    let failed = fx.env("encode.failed", |_| {});
    let (_, video) = short(&failed, &fx);
    assert!(!video.expect("video known").status_changed);

    // An event about an unknown video carries no projection.
    let other = fx.env("video.probed", |d| d["video_id"] = json!(OLD));
    assert_eq!(short(&other, &fx).1, None);
}
