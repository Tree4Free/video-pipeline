//! Projektion: Sortierung, Künstler und Papierkorb (Issue #92).

use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use vp_catalog::db::rejects::{self, RejectFilter};
use vp_catalog::db::videos::{self, VideoStatus as S};
use vp_catalog::db::{PageRequest, artists, migrations, sort_info, trash};
use vp_catalog::naming::Naming;
use vp_catalog::projection::rebuild::rebuild;
use vp_catalog::projection::{Outcome, apply};
use vp_common::generated::{Envelope, SorterConfig};
use vp_common::naming::{MatchConfig, fold};

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const TRASH: &str = "01JD80A2B4C6D8E0F1G3H5J7K9";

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

    /// Umschlag mit frischer Event-ID und aufsteigender Zeit; `f` passt `data` an.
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

    fn up_to_verified(&mut self) {
        for t in [
            "video.ingested",
            "video.probed",
            "hash.requested",
            "video.hashed",
            "encode.requested",
            "encode.started",
            "encode.completed",
            "verify.completed",
        ] {
            self.put(t);
        }
    }

    fn video_pk(&self) -> i64 {
        videos::get_by_correlation(&self.conn, VID)
            .unwrap()
            .unwrap()
            .id
    }

    fn artist(&self, name: &str) -> Option<artists::Artist> {
        artists::get_by_name(&self.conn, name).unwrap()
    }

    fn add_artist(&mut self, name: &str) {
        let key = name.to_lowercase();
        self.send("artist.added", |d| {
            d["name"] = json!(name);
            d["match_key"] = json!(key);
        });
    }

    fn dump(&self) -> Vec<Vec<String>> {
        ["artists", "artist_aliases", "sort_info", "trash"]
            .iter()
            .map(|t| {
                let mut stmt = self
                    .conn
                    .prepare(&format!("SELECT * FROM {t} ORDER BY 1, 2"))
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
            })
            .collect()
    }

    fn warnings(&self) -> String {
        videos::get_by_correlation(&self.conn, VID)
            .unwrap()
            .unwrap()
            .warnings
            .unwrap_or_default()
    }
}

#[test]
fn artist_added_with_aliases() {
    let mut fx = Fx::new();
    fx.send("artist.added", |d| {
        d["aliases"] = json!(["L. Muster", "Léna"])
    });
    let a = fx.artist("Lena Muster").unwrap();
    assert_eq!(a.match_key, "lena muster");
    assert_eq!(a.source, "separator");
    assert_eq!(
        artists::aliases(&fx.conn, a.id).unwrap(),
        ["l. muster", "lena"]
    );
}

/// Alias keys follow the configured sorter rules, identical to `vp_common::naming::fold`.
#[test]
fn alias_keys_use_configured_naming() {
    let cfg: SorterConfig = serde_json::from_value(json!({
        "ignore_leading_articles": true,
        "match": { "ignore_accents": false, "case_insensitive": true, "word_boundary": true }
    }))
    .unwrap();
    let naming = Naming::from(&cfg);
    assert_ne!(naming, Naming::default());
    let mut fx = Fx::new();
    let aliases = ["L. Muster", "Léna", "ÄÖ Ünd"];
    let e = fx.env("artist.added", |d| d["aliases"] = json!(aliases));
    apply(&fx.conn, &e, &naming).unwrap();
    let a = fx.artist("Lena Muster").unwrap();
    let expected: Vec<String> = aliases
        .iter()
        .map(|s| fold(s, MatchConfig::from(&cfg)))
        .collect();
    let mut stored = artists::aliases(&fx.conn, a.id).unwrap();
    let mut expected_sorted = expected.clone();
    stored.sort();
    expected_sorted.sort();
    assert_eq!(stored, expected_sorted);
    assert!(
        stored.contains(&"léna".to_string()),
        "accents kept: {stored:?}"
    );
    // Defaults would have folded the accent away.
    assert_ne!(stored, {
        let mut d: Vec<String> = aliases
            .iter()
            .map(|s| fold(s, MatchConfig::default()))
            .collect();
        d.sort();
        d
    });
}

#[test]
fn artist_added_is_idempotent_and_conflict_is_warning() {
    let mut fx = Fx::new();
    fx.put("artist.added");
    let before = fx.dump();
    assert_eq!(fx.send("artist.added", |_| {}), Outcome::Stored);
    assert_eq!(fx.dump(), before, "same content, new event id");
    // gleicher match_key, anderer Name: Warnung, Event bleibt gespeichert
    assert_eq!(
        fx.send("artist.added", |d| d["name"] = json!("LENA MUSTER")),
        Outcome::Stored
    );
    assert_eq!(fx.dump(), before);
    assert_eq!(artists::list(&fx.conn).unwrap().len(), 1);
}

#[test]
fn artist_renamed_keeps_old_key_as_alias() {
    let mut fx = Fx::new();
    fx.put("artist.added");
    fx.send("artist.renamed", |d| {
        d["match_key"] = json!("lena muster x")
    });
    assert!(fx.artist("Lena Muster").is_none());
    let a = fx.artist("Léna Muster").unwrap();
    assert_eq!(a.match_key, "lena muster x");
    assert_eq!(artists::aliases(&fx.conn, a.id).unwrap(), ["lena muster"]);
    let before = fx.dump();
    fx.send("artist.renamed", |d| {
        d["match_key"] = json!("lena muster x")
    });
    assert_eq!(fx.dump(), before, "already renamed");
    fx.send("artist.renamed", |d| d["old_name"] = json!("Unbekannt"));
    assert_eq!(fx.dump(), before, "unknown artist");
}

#[test]
fn artist_renamed_without_alias_drops_old_key() {
    let mut fx = Fx::new();
    fx.put("artist.added");
    let id = fx.artist("Lena Muster").unwrap().id;
    // Old key is already an alias of this artist (e.g. from an earlier event).
    artists::add_alias(&fx.conn, "lena muster", id).unwrap();
    let rename = |d: &mut Value| {
        d["match_key"] = json!("lena muster x");
        d["keep_old_name_as_alias"] = json!(false);
    };
    fx.send("artist.renamed", rename);
    let a = fx.artist("Léna Muster").unwrap();
    assert_eq!(a.match_key, "lena muster x");
    assert!(artists::aliases(&fx.conn, a.id).unwrap().is_empty());
    let before = fx.dump();
    fx.send("artist.renamed", rename);
    assert_eq!(fx.dump(), before, "duplicate delivery changes nothing");
}

#[test]
fn artist_merged_moves_aliases_and_sort_info() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.add_artist("Lena Muster");
    fx.add_artist("L. Muster");
    let (target, src) = (
        fx.artist("Lena Muster").unwrap(),
        fx.artist("L. Muster").unwrap(),
    );
    artists::add_alias(&fx.conn, "src-alias", src.id).unwrap();
    fx.send("sort.completed", |d| {
        d["artist"] = json!("L. Muster");
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    sort_info::set_suggestion(&fx.conn, fx.video_pk(), Some(src.id)).unwrap();

    fx.put("artist.merged");
    assert!(fx.artist("L. Muster").is_none(), "source deleted");
    assert_eq!(
        artists::aliases(&fx.conn, target.id).unwrap(),
        ["l. muster", "src-alias"]
    );
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!(si.artist_id, Some(target.id));
    assert_eq!(si.suggested_artist_id, Some(target.id));
    let before = fx.dump();
    fx.put("artist.merged"); // Quelle schon weg: No-op
    assert_eq!(fx.dump(), before);
}

#[test]
fn artist_merged_unknown_target_is_ignored() {
    let mut fx = Fx::new();
    fx.add_artist("L. Muster");
    let before = fx.dump();
    fx.put("artist.merged");
    assert_eq!(fx.dump(), before);
}

#[test]
fn sort_completed_fills_sort_info() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.put("artist.added");
    fx.send("sort.completed", |d| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!(si.artist_id, Some(fx.artist("Lena Muster").unwrap().id));
    assert_eq!(si.title, "Sommerlied");
    assert_eq!(si.rule, "separator");
    assert_eq!(si.suggested_artist_id, None);
}

#[test]
fn sort_completed_unknown_artist_warns_once() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    let strip = |d: &mut Value| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    };
    fx.send("sort.completed", strip);
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!(si.artist_id, None);
    assert!(fx.warnings().contains("unknown_artist"));
    let before = fx.dump();
    // Zweite Zustellung (STORED → STORED ist für #11 ein ungültiger Übergang, daher nur
    // die sort_info-Warnung zählen): sie wird nicht doppelt angelegt.
    fx.send("sort.completed", strip);
    assert_eq!(fx.dump(), before);
    assert_eq!(fx.warnings().matches("unknown_artist").count(), 1);
}

#[test]
fn sort_completed_without_artist_leaves_unsorted_without_warning() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.put("artist.added");
    fx.put("sort.unorganized");
    fx.put("sort.suggested");
    fx.send("sort.completed", |d| {
        let o = d.as_object_mut().unwrap();
        o.remove("replaced_video_id");
        o.remove("artist");
        o.insert("rule".into(), json!("no_artist"));
        o.insert(
            "path".into(),
            json!("library/_Ohne Künstler/Sommerlied.mp4"),
        );
    });
    let v = videos::get_by_correlation(&fx.conn, VID).unwrap().unwrap();
    assert_eq!(v.status, S::Stored);
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!((si.artist_id, si.rule.as_str()), (None, "no_artist"));
    assert_eq!(si.suggested_artist_id, None);
    assert!(!fx.warnings().contains("unknown_artist"));
    let filter = sort_info::SortInfoFilter {
        unorganized_only: true,
        ..Default::default()
    };
    let page = sort_info::list(&fx.conn, &filter, Default::default()).unwrap();
    assert_eq!(page.total, 0, "not listed as unsorted");
    assert!(sort_info::suggestion_groups(&fx.conn).unwrap().is_empty());

    // Assigning an artist later (library.moved) turns the rule into `manual`.
    fx.send("library.moved", |d| {
        d["from"] = json!("library/_Ohne Künstler/Sommerlied.mp4");
        d["to"] = json!("library/jkl/Lena Muster/Sommerlied.mp4");
        d["reason"] = json!("sort_assign");
        d["artist"] = json!("Lena Muster");
    });
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!(si.artist_id, Some(fx.artist("Lena Muster").unwrap().id));
    assert_eq!(si.rule, "manual");
}

#[test]
fn sort_unorganized_and_suggested() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.put("artist.added");
    fx.put("sort.suggested"); // ohne sort_info: nichts angelegt
    assert!(sort_info::get(&fx.conn, fx.video_pk()).unwrap().is_none());
    fx.put("sort.unorganized");
    assert_eq!(
        videos::get_by_correlation(&fx.conn, VID)
            .unwrap()
            .unwrap()
            .status,
        S::Unorganized
    );
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!((si.artist_id, si.rule.as_str()), (None, "unorganized"));
    fx.put("sort.suggested");
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!(
        si.suggested_artist_id,
        Some(fx.artist("Lena Muster").unwrap().id)
    );
    // unbekannter Künstler im Vorschlag: unverändert
    let before = fx.dump();
    fx.send("sort.suggested", |d| d["artist"] = json!("Niemand"));
    assert_eq!(fx.dump(), before);
}

#[test]
fn trash_lifecycle_by_ulid() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("trash.restored"); // vor trash.added: nur Warnung
    assert!(trash::get_by_ulid(&fx.conn, TRASH).unwrap().is_none());
    fx.put("trash.added");
    let e = trash::get_by_ulid(&fx.conn, TRASH).unwrap().unwrap();
    assert_eq!(e.video_id, Some(fx.video_pk()));
    assert_eq!(e.kind, "original");
    assert_eq!(e.size_bytes, 1_843_200_000);
    assert_eq!(e.path, "trash/01JD7W3K5Q8Z9X2M4N6P8R0T1V/original.mkv");
    assert!(e.in_trash());
    let before = fx.dump();
    fx.put("trash.added"); // gleicher Inhalt, neue Event-ID
    assert_eq!(fx.dump(), before);

    fx.put("trash.restored");
    let e = trash::get_by_ulid(&fx.conn, TRASH).unwrap().unwrap();
    assert!(e.restored_at.is_some() && !e.in_trash());
    let before = fx.dump();
    fx.put("trash.purged"); // schon wiederhergestellt: bleibt
    assert_eq!(fx.dump(), before);
}

const REJECT_PATH: &str = "rejected/01JD7W3K5Q8Z9X2M4N6P8R0T1V/original.mkv";

fn reject_state(fx: &Fx) -> (Option<String>, String) {
    let page = rejects::list(
        &fx.conn,
        &RejectFilter::default(),
        PageRequest {
            limit: 10,
            offset: 0,
        },
    )
    .unwrap();
    assert_eq!(page.items.len(), 1);
    (
        page.items[0].resolved.clone(),
        page.items[0].file_path.clone(),
    )
}

fn trash_reject(fx: &mut Fx, original: &str) {
    fx.send("trash.added", |d| {
        d["kind"] = json!("reject");
        d["original_path"] = json!(original);
        d["path"] = json!("trash/01JD7W3K5Q8Z9X2M4N6P8R0T1V/reject/original.mkv");
    });
}

#[test]
fn trashed_reject_is_deleted_and_reopened_on_restore() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.rejected");
    assert_eq!(reject_state(&fx), (None, REJECT_PATH.into()));
    trash_reject(&mut fx, REJECT_PATH);
    assert_eq!(
        reject_state(&fx),
        (Some("DELETED".into()), REJECT_PATH.into())
    );
    // Duplicate delivery changes nothing.
    let before = fx.dump();
    trash_reject(&mut fx, REJECT_PATH);
    assert_eq!(fx.dump(), before);

    fx.send("trash.restored", |d| {
        d["path"] = json!("rejected/01JD7W3K5Q8Z9X2M4N6P8R0T1V/original (2).mkv");
    });
    assert_eq!(
        reject_state(&fx),
        (
            None,
            "rejected/01JD7W3K5Q8Z9X2M4N6P8R0T1V/original (2).mkv".into()
        )
    );
    // Replayed restore must not touch a reject that was handled again in the meantime.
    let id = rejects::list(
        &fx.conn,
        &RejectFilter::default(),
        PageRequest {
            limit: 1,
            offset: 0,
        },
    )
    .unwrap()
    .items[0]
        .id;
    rejects::set_resolved(&fx.conn, id, rejects::RejectResolution::Retried).unwrap();
    fx.put("trash.restored");
    assert_eq!(reject_state(&fx).0.as_deref(), Some("RETRIED"));
}

#[test]
fn trashed_reject_without_matching_reject_is_ignored() {
    let mut fx = Fx::new();
    fx.put("video.ingested");
    fx.put("video.rejected");
    trash_reject(&mut fx, "rejected/other/file.mkv");
    assert_eq!(reject_state(&fx).0, None);
    assert!(trash::get_by_ulid(&fx.conn, TRASH).unwrap().is_some());
}

#[test]
fn trash_purged() {
    let mut fx = Fx::new();
    fx.put("trash.added"); // Video unbekannt: Eintrag ohne Video
    assert_eq!(
        trash::get_by_ulid(&fx.conn, TRASH)
            .unwrap()
            .unwrap()
            .video_id,
        None
    );
    fx.put("trash.purged");
    assert!(
        trash::get_by_ulid(&fx.conn, TRASH)
            .unwrap()
            .unwrap()
            .purged_at
            .is_some()
    );
}

#[test]
fn trash_purged_twice_is_idempotent() {
    let mut fx = Fx::new();
    fx.put("trash.added");
    fx.put("trash.purged");
    let first = trash::get_by_ulid(&fx.conn, TRASH).unwrap().unwrap();
    assert!(first.purged_at.is_some());
    let before = fx.dump();
    fx.put("trash.purged"); // re-sent confirmation: new envelope ID, same trash_id
    assert_eq!(fx.dump(), before);
    let again = trash::get_by_ulid(&fx.conn, TRASH).unwrap().unwrap();
    assert_eq!(again.purged_at, first.purged_at);
}

#[test]
fn duplicate_delivery_changes_nothing() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    let e = fx.env("artist.added", |_| {});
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
fn rebuild_reproduces_sorting_tables() {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.send("artist.added", |d| d["aliases"] = json!(["Muster, L."]));
    fx.add_artist("L. Muster");
    fx.add_artist("Other");
    fx.send("sort.completed", |d| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    fx.put("sort.suggested");
    fx.put("artist.renamed");
    fx.put("artist.merged");
    fx.put("trash.added");
    fx.put("trash.restored");
    fx.send("trash.added", |d| {
        d["trash_id"] = json!("01JD80A2B4C6D8E0F1G3H5J7KA");
        d["path"] = json!("trash/x/y.mkv");
    });
    fx.send("trash.purged", |d| {
        d["trash_id"] = json!("01JD80A2B4C6D8E0F1G3H5J7KA")
    });
    let before = fx.dump();
    assert!(before.iter().all(|t| !t.is_empty()), "{before:?}");
    rebuild(&mut fx.conn, &Naming::default()).unwrap();
    assert_eq!(fx.dump(), before);
    rebuild(&mut fx.conn, &Naming::default()).unwrap();
    assert_eq!(fx.dump(), before);
}

const MOVED_TO: &str = "library/jkl/Lena Muster-Berger/Sommerlied.mp4";

fn stored_path(fx: &Fx) -> Option<String> {
    videos::get_by_correlation(&fx.conn, VID)
        .unwrap()
        .unwrap()
        .stored_path
}

fn stored_fixture() -> Fx {
    let mut fx = Fx::new();
    fx.up_to_verified();
    fx.put("artist.added");
    fx.send("sort.completed", |d| {
        d.as_object_mut().unwrap().remove("replaced_video_id");
    });
    fx.send("artist.added", |d| {
        d["name"] = json!("Lena Muster-Berger");
        d["match_key"] = json!("lena muster-berger");
    });
    fx
}

#[test]
fn library_moved_updates_path_and_sort_info() {
    let mut fx = stored_fixture();
    assert_eq!(
        stored_path(&fx).as_deref(),
        Some("library/jkl/Lena Muster/Sommerlied.mp4")
    );
    fx.put("library.moved");
    assert_eq!(stored_path(&fx).as_deref(), Some(MOVED_TO));
    let v = videos::get_by_correlation(&fx.conn, VID).unwrap().unwrap();
    assert_eq!(v.status, S::Stored);
    let si = sort_info::get(&fx.conn, v.id).unwrap().unwrap();
    assert_eq!(
        si.artist_id,
        Some(fx.artist("Lena Muster-Berger").unwrap().id)
    );
    assert_eq!(si.title, "Sommerlied");
    assert_eq!(si.rule, "separator");
    assert!(!fx.warnings().contains("path_mismatch"));
}

#[test]
fn library_moved_rename_updates_path_and_title() {
    let mut fx = stored_fixture();
    let before = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    let renamed = "library/jkl/Lena Muster/Neuer Titel.mp4";
    let send = |fx: &mut Fx| {
        fx.send("library.moved", |d| {
            d["from"] = json!("library/jkl/Lena Muster/Sommerlied.mp4");
            d["to"] = json!(renamed);
            d["artist"] = json!("Lena Muster");
            d["title"] = json!("Neuer Titel");
            d["reason"] = json!("rename");
        })
    };
    send(&mut fx);
    assert_eq!(stored_path(&fx).as_deref(), Some(renamed));
    let v = videos::get_by_correlation(&fx.conn, VID).unwrap().unwrap();
    assert_eq!(v.status, S::Stored);
    let si = sort_info::get(&fx.conn, v.id).unwrap().unwrap();
    assert_eq!(si.title, "Neuer Titel");
    assert_eq!(si.artist_id, before.artist_id);
    let state = (fx.dump(), stored_path(&fx), fx.warnings());
    send(&mut fx);
    assert_eq!((fx.dump(), stored_path(&fx), fx.warnings()), state);
}

#[test]
fn library_moved_duplicate_delivery_changes_nothing() {
    let mut fx = stored_fixture();
    let e = fx.env("library.moved", |_| {});
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Stored
    );
    let before = (fx.dump(), stored_path(&fx), fx.warnings());
    // Same event id.
    assert_eq!(
        apply(&fx.conn, &e, &Naming::default()).unwrap(),
        Outcome::Duplicate
    );
    // Same content under a new event id.
    fx.put("library.moved");
    assert_eq!((fx.dump(), stored_path(&fx), fx.warnings()), before);
}

#[test]
fn library_moved_unknown_video_is_stored_only() {
    let mut fx = Fx::new();
    let out = fx.send("library.moved", |_| {});
    assert_eq!(out, Outcome::Stored);
    assert!(videos::get_by_correlation(&fx.conn, VID).unwrap().is_none());
}

#[test]
fn library_moved_with_other_from_warns_and_sets_to() {
    let mut fx = stored_fixture();
    fx.send("library.moved", |d| {
        d["from"] = json!("library/jkl/Somebody/Else.mp4")
    });
    assert_eq!(stored_path(&fx).as_deref(), Some(MOVED_TO));
    assert!(fx.warnings().contains("path_mismatch"));
}

#[test]
fn library_moved_unknown_artist_keeps_artist_id() {
    let mut fx = stored_fixture();
    let before = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    fx.send("library.moved", |d| d["artist"] = json!("Nobody Known"));
    let si = sort_info::get(&fx.conn, fx.video_pk()).unwrap().unwrap();
    assert_eq!(si.artist_id, before.artist_id);
    assert_eq!(stored_path(&fx).as_deref(), Some(MOVED_TO));
    assert!(fx.warnings().contains("unknown_artist"));
}

#[test]
fn library_moved_to_path_in_use_warns_instead_of_failing() {
    let mut fx = stored_fixture();
    let other = videos::insert(
        &fx.conn,
        &videos::NewVideo {
            correlation_id: "01JD7W3K5Q8Z9X2M4N6P8R0T2W".into(),
            original_name: "other.mp4".into(),
            origin: "manual".into(),
            origin_ref: None,
            status: S::Stored,
            sha256_original: "0".repeat(64),
            created_at: "2026-11-23T00:00:00Z".into(),
        },
    )
    .unwrap();
    videos::set_stored(
        &fx.conn,
        other,
        Some(MOVED_TO),
        None,
        "2026-11-23T00:00:00Z",
    )
    .unwrap();
    fx.put("library.moved");
    assert_eq!(
        stored_path(&fx).as_deref(),
        Some("library/jkl/Lena Muster/Sommerlied.mp4")
    );
    assert!(fx.warnings().contains("path_conflict"));
}
