//! Tests für `vp.library.rename` ([`super::rename`]).

use std::fs;

use serde_json::json;
use vp_common::generated::{LibraryMovedV1Reason, LibraryRenameV1, SortFailedV1, Ulid};

use super::marker::{MovePlan, MoveStage, SortMarker};
use super::tests::{
    self, Fx, REENC, VID, VID2, assert_valid, cmd_id, fixture, lib_file, marker_of, moved_events,
    placed_original, reenc, reenc_verify, rel_fixture, types, vid,
};
use super::*;

const RC: &str = "01JD7X0000000000000000006A";
const RC2: &str = "01JD7X0000000000000000006B";

fn rcmd(video: &str, title: &str) -> LibraryRenameV1 {
    serde_json::from_value(json!({ "video_id": video, "title": title, "requested_by": "admin" }))
        .unwrap()
}

async fn run(fx: &Fx, id: &str, video: &str, title: &str, em: &MemoryEmitter) -> RenameOutcome {
    rename(&cmd_id(id), &rcmd(video, title), &fx.env, em)
        .await
        .unwrap()
}

fn failed(em: &MemoryEmitter) -> Vec<(Ulid, SortFailedV1)> {
    em.sent()
        .iter()
        .filter_map(|e| match &e.event {
            SortEvent::Failed(f) => Some((e.id.clone(), f.clone())),
            _ => None,
        })
        .collect()
}

fn assert_rejected(fx: &Fx, em: &MemoryEmitter, code: &str, files_before: &[String]) {
    let f = failed(em);
    assert_eq!(f.len(), 1, "{:?}", types(em));
    assert_eq!(f[0].1.error.as_str(), code);
    assert_eq!(types(em), ["sort.failed"]);
    assert_eq!(&fx.files(), files_before, "nothing moved");
    assert_valid(&em.sent());
}

#[tokio::test]
async fn rename_moves_file_and_emits_one_moved() {
    let fx = rel_fixture();
    let from = lib_file(&fx, VID, "Lena Muster", "Lied", "content");
    let em = MemoryEmitter::new();
    let out = run(&fx, RC, VID, "Neuer Titel", &em).await;
    let to = "library/x/Lena Muster/Neuer Titel.mp4";
    assert_eq!(out, RenameOutcome::Renamed { path: to.into() });
    assert_eq!(fx.read(to), "content");
    assert!(!fx.exists(&from));
    assert_eq!(types(&em), ["library.moved"]);
    let m = &moved_events(&em)[0];
    assert_eq!(m.reason, LibraryMovedV1Reason::Rename);
    assert_eq!(m.from.as_str(), from);
    assert_eq!(m.to.as_str(), to);
    assert_eq!(m.artist.as_ref().unwrap().as_str(), "Lena Muster");
    assert_eq!(m.title.as_ref().unwrap().as_str(), "Neuer Titel");
    assert_eq!(em.sent()[0].causation_id, cmd_id(RC));
    let marker = marker_of(&fx);
    assert_eq!(marker.moves.len(), 1);
    assert_eq!(marker.moves[0].reason, LibraryMovedV1Reason::Rename);
    assert!(marker.moves[0].strict);
    let cur = library_index::current(&marker).unwrap();
    assert_eq!((cur.path.as_str(), cur.title.as_str()), (to, "Neuer Titel"));
    assert_eq!(cur.artist.as_deref(), Some("Lena Muster"));
    assert_valid(&em.sent());
}

#[tokio::test]
async fn rename_keeps_extension_and_folder() {
    let fx = rel_fixture();
    let from = lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let mkv = from.replace(".mp4", ".mkv");
    fs::rename(fx.root.join(&from), fx.root.join(&mkv)).unwrap();
    let mut marker = marker_of(&fx);
    marker.target = mkv.clone();
    marker
        .save(&fx.root.join(format!("staging/{VID}")))
        .unwrap();
    let em = MemoryEmitter::new();
    let out = run(&fx, RC, VID, "Neu", &em).await;
    assert_eq!(
        out,
        RenameOutcome::Renamed {
            path: "library/x/Lena Muster/Neu.mkv".into()
        }
    );
}

#[tokio::test]
async fn rename_normalizes_title_to_nfc() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let em = MemoryEmitter::new();
    let out = run(&fx, RC, VID, "A\u{0308}ther", &em).await;
    let to = "library/x/Lena Muster/\u{c4}ther.mp4";
    assert_eq!(out, RenameOutcome::Renamed { path: to.into() });
    assert!(fx.exists(to));
    assert_eq!(moved_events(&em)[0].to.as_str(), to);
    assert_valid(&em.sent());
}

#[tokio::test]
async fn rename_finds_source_stored_in_nfd() {
    let fx = rel_fixture();
    let nfc = lib_file(&fx, VID, "Lena Muster", "\u{c4}ther", "c");
    let nfd = "library/x/Lena Muster/A\u{0308}ther.mp4";
    fs::rename(fx.root.join(&nfc), fx.root.join(nfd)).unwrap();
    let em = MemoryEmitter::new();
    let out = run(&fx, RC, VID, "Neu", &em).await;
    assert!(matches!(out, RenameOutcome::Renamed { .. }));
    assert_eq!(fx.read("library/x/Lena Muster/Neu.mp4"), "c");
    assert!(!fx.exists(nfd));
}

#[tokio::test]
async fn invalid_names_are_rejected_without_moving() {
    for bad in ["a/b", "con", ".hidden", &"a".repeat(300), "x\u{7}y", "end "] {
        let fx = rel_fixture();
        lib_file(&fx, VID, "Lena Muster", "Lied", "c");
        let before = fx.files();
        let em = MemoryEmitter::new();
        assert_eq!(run(&fx, RC, VID, bad, &em).await, RenameOutcome::Rejected);
        assert_rejected(&fx, &em, "invalid_name", &before);
        assert!(marker_of(&fx).moves.is_empty(), "{bad:?}");
    }
}

#[tokio::test]
async fn occupied_target_is_rejected_for_other_video_foreign_file_and_variants() {
    let cases: [(&str, Option<&str>); 4] = [
        ("Neu", None),
        ("Neu", Some("library/x/Lena Muster/Neu.mp4")),
        ("Neu", Some("library/x/Lena Muster/neu.mp4")),
        (
            "\u{c4}ther",
            Some("library/x/Lena Muster/A\u{0308}ther.mp4"),
        ),
    ];
    for (i, (title, foreign)) in cases.into_iter().enumerate() {
        let fx = rel_fixture();
        lib_file(&fx, VID, "Lena Muster", "Lied", "c");
        match foreign {
            Some(p) => fx.put(p, "foreign"),
            None => {
                lib_file(&fx, VID2, "Lena Muster", "Neu", "other");
            }
        }
        let before = fx.files();
        let em = MemoryEmitter::new();
        assert_eq!(run(&fx, RC, VID, title, &em).await, RenameOutcome::Rejected);
        assert_rejected(&fx, &em, "target_exists", &before);
        assert!(marker_of(&fx).moves.is_empty(), "case {i}");
        assert!(fx.exists("library/x/Lena Muster/Lied.mp4"));
    }
}

#[tokio::test]
async fn case_only_rename_of_same_file_is_executed() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Lena Muster", "lied", "c");
    let em = MemoryEmitter::new();
    let out = run(&fx, RC, VID, "Lied", &em).await;
    assert_eq!(
        out,
        RenameOutcome::Renamed {
            path: "library/x/Lena Muster/Lied.mp4".into()
        }
    );
    assert_eq!(fx.read("library/x/Lena Muster/Lied.mp4"), "c");
    assert_eq!(types(&em), ["library.moved"]);
}

#[tokio::test]
async fn unchanged_name_sends_nothing() {
    let fx = rel_fixture();
    let from = lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let em = MemoryEmitter::new();
    let out = run(&fx, RC, VID, "Lied", &em).await;
    assert_eq!(out, RenameOutcome::Unchanged { path: from });
    assert!(em.sent().is_empty());
    assert!(marker_of(&fx).moves.is_empty());
}

#[tokio::test]
async fn not_in_library_is_rejected() {
    // Unknown video.
    let fx = rel_fixture();
    let em = MemoryEmitter::new();
    assert_eq!(run(&fx, RC, VID, "Neu", &em).await, RenameOutcome::Rejected);
    assert_rejected(&fx, &em, "not_in_library", &[]);

    // Library file missing on disk.
    let fx = rel_fixture();
    let p = lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    fs::remove_file(fx.root.join(p)).unwrap();
    let em = MemoryEmitter::new();
    assert_eq!(run(&fx, RC, VID, "Neu", &em).await, RenameOutcome::Rejected);
    assert_rejected(&fx, &em, "not_in_library", &[]);
    assert!(marker_of(&fx).moves.is_empty());
}

#[tokio::test]
async fn video_in_unorganized_is_not_in_library() {
    let fx = rel_fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = tests::verify("Unbekannt.mp4", None, "mp4", false);
    place(
        &tests::input(v, None),
        &fx.env,
        &crate::remux::testing::NoRemux,
        &em,
    )
    .await
    .unwrap();
    let before = fx.files();
    let em = MemoryEmitter::new();
    assert_eq!(run(&fx, RC, VID, "Neu", &em).await, RenameOutcome::Rejected);
    assert_rejected(&fx, &em, "not_in_library", &before);
}

#[tokio::test]
async fn redelivery_moves_once_with_same_ids() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let em = MemoryEmitter::new();
    let first = run(&fx, RC, VID, "Neu", &em).await;
    let sent = em.sent();
    let files = fx.files();
    let again = run(&fx, RC, VID, "Neu", &em).await;
    assert_eq!(first, again);
    assert_eq!(em.sent(), sent, "no second move, no second event");
    assert_eq!(fx.files(), files);
    assert_eq!(marker_of(&fx).moves.len(), 1);
}

#[tokio::test]
async fn rename_resumes_after_emit_failure() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let em = MemoryEmitter::new();
    em.fail_after(0);
    let r = rename(&cmd_id(RC), &rcmd(VID, "Neu"), &fx.env, &em).await;
    assert!(r.is_err());
    assert!(em.sent().is_empty());
    em.clear_failure();
    let out = run(&fx, RC, VID, "Neu", &em).await;
    assert!(matches!(out, RenameOutcome::Renamed { .. }));
    assert_eq!(moved_events(&em).len(), 1);
    assert_eq!(fx.read("library/x/Lena Muster/Neu.mp4"), "c");
}

#[tokio::test]
async fn rename_resumes_after_crash_between_rename_and_marker_update() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let em = MemoryEmitter::new();
    em.fail_after(0);
    let _ = rename(&cmd_id(RC), &rcmd(VID, "Neu"), &fx.env, &em).await;
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut marker = SortMarker::load(&dir).unwrap().unwrap();
    marker.moves[0].stage = MoveStage::Planned;
    marker.save(&dir).unwrap();
    em.clear_failure();
    let out = run(&fx, RC, VID, "Neu", &em).await;
    assert!(matches!(out, RenameOutcome::Renamed { .. }));
    assert_eq!(moved_events(&em).len(), 1);
    assert_eq!(fx.read("library/x/Lena Muster/Neu.mp4"), "c");
    assert_eq!(marker_of(&fx).moves.len(), 1);
}

#[tokio::test]
async fn target_taken_after_planning_drops_the_plan() {
    let fx = rel_fixture();
    let from = lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let to = "library/x/Lena Muster/Neu.mp4";
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut marker = SortMarker::load(&dir).unwrap().unwrap();
    marker.moves.push(MovePlan {
        cause_event_id: RC.into(),
        reason: LibraryMovedV1Reason::Rename,
        from: from.clone(),
        to: to.into(),
        artist: Some("Lena Muster".into()),
        title: "Neu".into(),
        add_artist_match_key: None,
        artist_event_id: new_ulid(),
        event_id: new_ulid(),
        stage: MoveStage::Planned,
        emitted: 0,
        strict: true,
    });
    marker.save(&dir).unwrap();
    fx.put(to, "foreign");
    let before = fx.files();
    let em = MemoryEmitter::new();
    assert_eq!(run(&fx, RC, VID, "Neu", &em).await, RenameOutcome::Rejected);
    assert_rejected(&fx, &em, "target_exists", &before);
    assert!(marker_of(&fx).moves.is_empty(), "plan dropped");
    // A later rename of the same video works.
    let out = run(&fx, RC2, VID, "Anders", &MemoryEmitter::new()).await;
    assert!(matches!(out, RenameOutcome::Renamed { .. }));
    assert_eq!(fx.read("library/x/Lena Muster/Anders.mp4"), "c");
    assert_eq!(fx.read(to), "foreign");
}

#[tokio::test]
async fn redelivered_rejection_has_the_same_event_id() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    let em = MemoryEmitter::new();
    run(&fx, RC, VID, "a/b", &em).await;
    run(&fx, RC, VID, "a/b", &em).await;
    let f = failed(&em);
    assert_eq!(f.len(), 2);
    assert_eq!(f[0].0, f[1].0);
    assert_ne!(f[0].0, cmd_id(RC));
    assert_eq!(em.sent()[0].causation_id, cmd_id(RC));
}

#[tokio::test]
async fn rename_after_artist_rename_uses_current_path() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Abba", "Lied", "c");
    let em = MemoryEmitter::new();
    move_artist(
        &cmd_id("01JD7X0000000000000000005A"),
        &["Abba".to_owned()],
        "Zappa",
        LibraryMovedV1Reason::ArtistRenamed,
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    let out = run(&fx, RC, VID, "Neu", &em).await;
    assert_eq!(
        out,
        RenameOutcome::Renamed {
            path: "library/wxyz/Zappa/Neu.mp4".into()
        }
    );
    let m = moved_events(&em);
    assert_eq!(m.len(), 2);
    assert_eq!(m[1].from.as_str(), "library/wxyz/Zappa/Lied.mp4");
    assert_eq!(m[1].artist.as_ref().unwrap().as_str(), "Zappa");
    assert_valid(&em.sent());
    let _ = vid(VID);
}

#[tokio::test]
async fn rename_then_reencode_uses_new_path() {
    let fx = fixture();
    placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let em = MemoryEmitter::new();
    let out = run(&fx, RC, VID, "Neu", &em).await;
    let old = "library/jkl/Lena Muster/Neu.mkv";
    assert_eq!(out, RenameOutcome::Renamed { path: old.into() });
    let v = reenc_verify(&fx, "mp4", "original");
    let out = reenc(&fx, REENC, &v, &em).await.unwrap();
    let new = "library/jkl/Lena Muster/Neu.mp4";
    assert_eq!(out, ReencodeOutcome::Applied { path: new.into() });
    assert_eq!(fx.read(new), "encoded");
    assert!(!fx.exists(old));
    assert_eq!(library_index::current(&marker_of(&fx)).unwrap().path, new);
    assert_valid(&em.sent());
}

#[test]
fn old_marker_without_strict_loads_as_false() {
    let plan: MovePlan = serde_json::from_value(json!({
        "cause_event_id": RC, "reason": "artist_renamed", "from": "a.mp4", "to": "b.mp4",
        "artist": "A", "title": "t", "artist_event_id": RC, "event_id": RC2, "stage": "planned"
    }))
    .unwrap();
    assert!(!plan.strict);
}
