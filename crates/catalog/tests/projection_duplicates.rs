//! Projection: duplicate cases and exceptions (issue #91).

use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use vp_catalog::db::duplicates::{self as dups, DuplicateStatus as D};
use vp_catalog::db::migrations;
use vp_catalog::db::videos::{self, VideoStatus as S};
use vp_catalog::naming::Naming;
use vp_catalog::projection::rebuild::rebuild;
use vp_catalog::projection::{Outcome, apply};
use vp_common::generated::Envelope;

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const OLD: &str = "01J9QH2B4C6D8E0F1G3H5J7K9M";
const GHOST: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T9Z";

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

    /// Envelope from the example of `ty` with a fresh id and rising time; `f` edits `data`.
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

    /// New video hashed, existing video (`OLD`) ingested.
    fn up_to_hashed(&mut self) {
        for t in [
            "video.ingested",
            "video.probed",
            "hash.requested",
            "video.hashed",
        ] {
            self.put(t);
        }
        self.send("video.ingested", |d| d["video_id"] = json!(OLD));
    }

    fn detected(&mut self) {
        self.up_to_hashed();
        self.put("video.duplicate_detected");
    }

    fn resolve(&mut self, action: &str) -> Outcome {
        self.send("duplicate.resolve", |d| d["action"] = json!(action))
    }

    fn pk(&self, ulid: &str) -> i64 {
        videos::get_by_correlation(&self.conn, ulid)
            .unwrap()
            .unwrap()
            .id
    }

    fn status(&self, ulid: &str) -> S {
        videos::get_by_correlation(&self.conn, ulid)
            .unwrap()
            .unwrap()
            .status
    }

    fn cases(&self) -> Vec<dups::Duplicate> {
        dups::for_video(&self.conn, self.pk(VID)).unwrap()
    }

    fn exceptions(&self) -> Vec<(i64, i64)> {
        dups::list_exceptions(&self.conn).unwrap()
    }

    fn events(&self) -> i64 {
        self.conn
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    fn dump(&self) -> Vec<Vec<String>> {
        ["duplicates", "duplicate_exceptions"]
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
fn detected_opens_case_with_comparison() {
    let mut fx = Fx::new();
    fx.detected();
    let cases = fx.cases();
    assert_eq!(cases.len(), 1);
    let d = &cases[0];
    assert_eq!(d.video_id, fx.pk(VID));
    assert_eq!(d.existing_id, fx.pk(OLD));
    assert_eq!(d.match_type, "perceptual");
    assert_eq!(d.query_match_pct, Some(97.4));
    assert_eq!(d.target_match_pct, Some(95.1));
    assert_eq!(d.new_is_better, Some(true));
    assert_eq!(d.status, D::Open);
    assert_eq!(d.resolved_at, None);
    let cmp: Value = serde_json::from_str(d.comparison.as_deref().unwrap()).unwrap();
    assert_eq!(cmp["decisive_criterion"], "resolution");
    let th: Value = serde_json::from_str(d.thresholds.as_deref().unwrap()).unwrap();
    assert_eq!(th["candidate_min_hits"], 8);
    assert_eq!(fx.status(VID), S::Duplicate);
    assert!(fx.exceptions().is_empty());
}

#[test]
fn match_completed_and_unique_change_no_duplicate_table() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.put("match.completed");
    assert!(fx.cases().is_empty());
    fx.put("video.unique");
    assert!(fx.cases().is_empty());
    assert!(fx.exceptions().is_empty());
}

#[test]
fn unique_keeps_open_case() {
    let mut fx = Fx::new();
    fx.detected();
    fx.put("video.unique"); // invalid from DUPLICATE; must not touch the case
    assert_eq!(fx.cases()[0].status, D::Open);
}

#[test]
fn replace_path() {
    let mut fx = Fx::new();
    fx.detected();
    fx.resolve("replace");
    let d = &fx.cases()[0];
    assert_eq!(d.status, D::Replaced);
    assert_eq!(d.resolved_by.as_deref(), Some("admin"));
    assert_eq!(d.resolved_at.as_deref(), Some("2027-01-15T08:00:07.000Z"));
    assert!(fx.exceptions().is_empty());
    // v0.7: the video stays DUPLICATE until the analyzer queues the sort (`sort.requested`);
    // the sorter finishes the swap later.
    assert_eq!(fx.status(VID), S::Duplicate);
}

#[test]
fn discard_path() {
    let mut fx = Fx::new();
    fx.detected();
    fx.resolve("discard");
    assert_eq!(fx.cases()[0].status, D::Discarded);
    assert!(fx.exceptions().is_empty());
    assert_eq!(fx.status(VID), S::Discarded);
}

#[test]
fn not_duplicate_path_adds_exception() {
    let mut fx = Fx::new();
    fx.detected();
    fx.resolve("not_duplicate");
    assert_eq!(fx.cases()[0].status, D::NotDuplicate);
    let (a, b) = (fx.pk(VID), fx.pk(OLD));
    assert_eq!(fx.exceptions(), vec![(a.min(b), a.max(b))]);
    // The same pair in the other order is the same exception.
    dups::add_exception(&fx.conn, b, a).unwrap();
    assert_eq!(fx.exceptions().len(), 1);
}

#[test]
fn defer_changes_nothing() {
    let mut fx = Fx::new();
    fx.detected();
    let before = fx.dump();
    fx.resolve("defer");
    assert_eq!(fx.dump(), before);
    assert_eq!(fx.cases()[0].status, D::Open);
    assert_eq!(fx.status(VID), S::Duplicate);
}

#[test]
fn redelivery_and_same_content_are_idempotent() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    let e = fx.env("video.duplicate_detected", |_| {});
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Stored
    );
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Duplicate
    );
    // Same content under a new event id.
    fx.put("video.duplicate_detected");
    assert_eq!(fx.cases().len(), 1);

    let r = fx.env("duplicate.resolve", |d| {
        d["action"] = json!("not_duplicate")
    });
    assert_eq!(
        apply(&fx.conn, &r, &Naming::default()).unwrap(),
        Outcome::Stored
    );
    let after_first = fx.dump();
    assert_eq!(
        apply(&fx.conn, &r, &Naming::default()).unwrap(),
        Outcome::Duplicate
    );
    fx.resolve("not_duplicate"); // new id, no open case left
    assert_eq!(fx.dump(), after_first);
    assert_eq!(fx.exceptions().len(), 1);
}

#[test]
fn resolve_without_open_case_changes_nothing() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    let before = fx.dump();
    fx.resolve("replace");
    assert_eq!(fx.dump(), before);
    assert_eq!(fx.status(VID), S::Hashed);
}

#[test]
fn unknown_existing_video_warns_without_case() {
    let mut fx = Fx::new();
    fx.up_to_hashed();
    fx.send("video.duplicate_detected", |d| {
        d["existing_video_id"] = json!(GHOST)
    });
    assert!(fx.cases().is_empty());
    let w = videos::get_by_correlation(&fx.conn, VID)
        .unwrap()
        .unwrap()
        .warnings
        .unwrap();
    assert!(w.contains("unknown_existing_video"), "{w}");
    assert_eq!(fx.events(), 6);
}

#[test]
fn unknown_new_video_is_stored_only() {
    let mut fx = Fx::new();
    fx.send("video.ingested", |d| d["video_id"] = json!(OLD));
    fx.put("video.duplicate_detected");
    fx.put("duplicate.resolve");
    assert!(dups::list_exceptions(&fx.conn).unwrap().is_empty());
    let n: i64 = fx
        .conn
        .query_row("SELECT COUNT(*) FROM duplicates", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(fx.events(), 3);
}

#[test]
fn rebuild_reproduces_tables() {
    let mut fx = Fx::new();
    fx.detected();
    fx.put("match.completed");
    fx.resolve("defer");
    fx.resolve("not_duplicate");
    fx.resolve("not_duplicate");
    let before = fx.dump();
    assert!(!before[0].is_empty() && !before[1].is_empty());
    let stats = rebuild(&mut fx.conn, &Naming::default()).unwrap();
    assert_eq!(stats.skipped, 0);
    assert_eq!(fx.dump(), before);
}
