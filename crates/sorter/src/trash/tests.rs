use crate::remux::testing::NoRemux;
use std::fs;

use serde_json::json;
use vp_common::generated::{
    DuplicateResolveV1, RejectTrashV1, TrashKind, TrashPurgeV1, TrashRestoreV1, Ulid,
};
use vp_common::paths::StorageRoot;

use super::*;
use crate::library::tests::{
    OLD, VID, assert_valid, fixture, input, request, request_input, types, verify,
};
use crate::library::{MemoryEmitter, SortEnvelope, place};

const CMD: &str = "01JD7X0000000000000000004A";
const CMD2: &str = "01JD7X0000000000000000004B";

fn cmd_id(s: &str) -> Ulid {
    Ulid::try_from(s).unwrap()
}

fn resolve(action: &str) -> DuplicateResolveV1 {
    serde_json::from_value(json!({
        "action": action, "existing_video_id": OLD, "requested_by": "tester", "video_id": VID
    }))
    .unwrap()
}

fn restore_cmd(id: &str) -> TrashRestoreV1 {
    serde_json::from_value(json!({ "requested_by": "tester", "trash_id": id })).unwrap()
}

fn purge_ids(ids: &[&str]) -> TrashPurgeV1 {
    serde_json::from_value(json!({ "requested_by": "tester", "trash_ids": ids })).unwrap()
}

fn purge_all() -> TrashPurgeV1 {
    serde_json::from_value(json!({ "requested_by": "tester", "all": true })).unwrap()
}

fn storage_of(fx: &crate::library::tests::Fx) -> StorageRoot {
    fx.env.storage.clone()
}

fn entries(fx: &crate::library::tests::Fx) -> Vec<TrashEntry> {
    TrashIndex::new(&fx.env.storage).list().unwrap()
}

/// Legt `original` (und optional `replaced`) über `place` in den Papierkorb.
async fn placed_with_trash(
    fx: &crate::library::tests::Fx,
    em: &MemoryEmitter,
    replace: bool,
) -> Vec<TrashEntry> {
    fx.stage("mp4");
    let old = "library/jkl/Lena Muster/Lied.mp4";
    if replace {
        fx.put(old, "old version");
    }
    let v = verify("Lena Muster - Lied.mkv", None, "mp4", replace);
    place(&input(v, replace.then_some(old)), &fx.env, &NoRemux, em)
        .await
        .unwrap();
    entries(fx)
}

fn added_ids(em: &MemoryEmitter) -> Vec<String> {
    em.sent()
        .iter()
        .filter_map(|e| match &e.event {
            SortEvent::TrashAdded(t) => Some(t.trash_id.to_string()),
            _ => None,
        })
        .collect()
}

fn restored(em: &MemoryEmitter) -> Vec<SortEnvelope> {
    em.sent()
        .into_iter()
        .filter(|e| matches!(e.event, SortEvent::Restored(_)))
        .collect()
}

#[tokio::test]
async fn place_indexes_original_and_replaced_with_stable_ids() {
    let fx = fixture();
    let em = MemoryEmitter::new();
    let list = placed_with_trash(&fx, &em, true).await;
    assert_eq!(list.len(), 2);
    let kinds: Vec<_> = list.iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&TrashKind::Original) && kinds.contains(&TrashKind::Replaced));
    let mut ids = added_ids(&em);
    ids.sort();
    let mut indexed: Vec<_> = list.iter().map(|e| e.trash_id.clone()).collect();
    indexed.sort();
    assert_eq!(ids, indexed, "trash.added exactly once per index entry");
    for e in &list {
        assert_eq!(e.state, TrashState::InTrash);
        assert!(fx.exists(&e.path));
    }
}

#[tokio::test]
async fn discard_duplicate_moves_whole_folder_and_is_idempotent() {
    let fx = fixture();
    fx.put(&format!("duplicates/{VID}/original.mkv"), "dup");
    fx.put(&format!("duplicates/{VID}/ingest.json"), "{}");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let c = cmd_id(CMD);
    let out = discard_duplicate(&c, &resolve("discard"), &st, &em)
        .await
        .unwrap();
    assert!(matches!(out, DiscardOutcome::Discarded { .. }));
    assert!(!fx.exists(&format!("duplicates/{VID}")));
    assert_eq!(
        fx.read(&format!("trash/{VID}/discarded_duplicate/original.mkv")),
        "dup"
    );
    assert!(fx.exists(&format!("trash/{VID}/discarded_duplicate/ingest.json")));
    assert_eq!(types(&em), ["trash.added"]);
    let first = em.sent();
    assert_valid(&first);
    let SortEvent::TrashAdded(t) = &first[0].event else {
        panic!()
    };
    assert_eq!(t.kind, TrashKind::DiscardedDuplicate);
    assert_eq!(
        t.original_path.as_str(),
        format!("duplicates/{VID}/original.mkv")
    );
    assert_eq!(t.size_bytes, 3);
    assert_eq!(first[0].causation_id, c);
    // Same command again: nothing moves, nothing is sent.
    discard_duplicate(&c, &resolve("discard"), &st, &em)
        .await
        .unwrap();
    assert_eq!(em.sent(), first);
    assert_eq!(entries(&fx).len(), 1);
}

#[tokio::test]
async fn discard_ignores_other_actions_and_missing_folder() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let c = cmd_id(CMD);
    for a in ["replace", "not_duplicate", "defer"] {
        assert_eq!(
            discard_duplicate(&c, &resolve(a), &st, &em).await.unwrap(),
            DiscardOutcome::NotApplicable
        );
    }
    assert_eq!(
        discard_duplicate(&c, &resolve("discard"), &st, &em)
            .await
            .unwrap(),
        DiscardOutcome::Missing
    );
    assert!(em.sent().is_empty());
}

#[tokio::test]
async fn discard_resumes_after_emit_failure_with_same_event_id() {
    let fx = fixture();
    fx.put(&format!("duplicates/{VID}/original.mkv"), "dup");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let c = cmd_id(CMD);
    em.fail_after(0);
    let err = discard_duplicate(&c, &resolve("discard"), &st, &em)
        .await
        .unwrap_err();
    assert!(!err.is_permanent(), "{err:?}");
    assert!(fx.exists(&format!("trash/{VID}/discarded_duplicate/original.mkv")));
    em.clear_failure();
    discard_duplicate(&c, &resolve("discard"), &st, &em)
        .await
        .unwrap();
    assert_eq!(types(&em), ["trash.added"]);
    assert_eq!(em.sent()[0].id.to_string(), entries(&fx)[0].added_event_id);
}

#[tokio::test]
async fn restore_original_and_replaced_to_original_place() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, true).await;
    for e in &list {
        let out = restore(&cmd_id(CMD), &restore_cmd(&e.trash_id), &st, &em)
            .await
            .unwrap();
        assert_eq!(
            out,
            RestoreOutcome::Restored {
                path: e.original_path.clone()
            }
        );
        assert!(fx.exists(&e.original_path) && !fx.exists(&e.path));
    }
    assert_eq!(fx.read(&format!("work/{VID}/original.mkv")), "original");
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.mp4"), "old version");
    assert!(
        !fx.exists(&format!("trash/{VID}")),
        "empty trash folders are tidied"
    );
    let ev = restored(&em);
    assert_eq!(ev.len(), 2);
    assert_valid(&ev);
    // trash_id of restored == trash_id of added.
    let mut a = added_ids(&em);
    let mut r: Vec<_> = ev
        .iter()
        .map(|e| match &e.event {
            SortEvent::Restored(r) => r.trash_id.to_string(),
            _ => unreachable!(),
        })
        .collect();
    a.sort();
    r.sort();
    assert_eq!(a, r);
}

#[tokio::test]
async fn restore_with_collision_takes_free_name_and_never_overwrites() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, false).await;
    let e = &list[0];
    fx.put(&e.original_path, "someone else");
    let out = restore(&cmd_id(CMD), &restore_cmd(&e.trash_id), &st, &em)
        .await
        .unwrap();
    assert_eq!(
        out,
        RestoreOutcome::Restored {
            path: format!("work/{VID}/original (2).mkv")
        }
    );
    assert_eq!(fx.read(&e.original_path), "someone else");
    assert_eq!(fx.read(&format!("work/{VID}/original (2).mkv")), "original");
    let SortEvent::Restored(r) = &restored(&em)[0].event else {
        panic!()
    };
    assert_eq!(r.path.as_str(), format!("work/{VID}/original (2).mkv"));
}

#[tokio::test]
async fn restore_discarded_duplicate_brings_folder_with_marker_back() {
    let fx = fixture();
    fx.put(&format!("duplicates/{VID}/original.mkv"), "dup");
    fx.put(&format!("duplicates/{VID}/ingest.json"), "{}");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    discard_duplicate(&cmd_id(CMD), &resolve("discard"), &st, &em)
        .await
        .unwrap();
    let id = entries(&fx)[0].trash_id.clone();
    restore(&cmd_id(CMD2), &restore_cmd(&id), &st, &em)
        .await
        .unwrap();
    assert_eq!(fx.read(&format!("duplicates/{VID}/original.mkv")), "dup");
    assert!(fx.exists(&format!("duplicates/{VID}/ingest.json")));
    assert!(!fx.exists(&format!("trash/{VID}")));
    assert_valid(&em.sent());
    // A stale repeat of the discard command does not discard again.
    discard_duplicate(&cmd_id(CMD), &resolve("discard"), &st, &em)
        .await
        .unwrap();
    assert!(fx.exists(&format!("duplicates/{VID}/original.mkv")));
    assert_eq!(types(&em), ["trash.added", "trash.restored"]);
}

#[tokio::test]
async fn restore_discarded_duplicate_into_occupied_folder_fails_permanently() {
    let fx = fixture();
    fx.put(&format!("duplicates/{VID}/original.mkv"), "dup");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    discard_duplicate(&cmd_id(CMD), &resolve("discard"), &st, &em)
        .await
        .unwrap();
    fx.put(&format!("duplicates/{VID}/original.mkv"), "new arrival");
    let id = entries(&fx)[0].trash_id.clone();
    let err = restore(&cmd_id(CMD2), &restore_cmd(&id), &st, &em)
        .await
        .unwrap_err();
    assert!(err.is_permanent(), "{err:?}");
    assert_eq!(
        fx.read(&format!("duplicates/{VID}/original.mkv")),
        "new arrival"
    );
    assert!(fx.exists(&format!("trash/{VID}/discarded_duplicate/original.mkv")));
    assert_eq!(entries(&fx)[0].state, TrashState::InTrash);
}

#[tokio::test]
async fn restore_is_idempotent_and_resumes_with_same_event_id() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, false).await;
    let id = list[0].trash_id.clone();
    let base = em.sent().len();
    em.fail_after(0);
    assert!(
        restore(&cmd_id(CMD), &restore_cmd(&id), &st, &em)
            .await
            .is_err()
    );
    let TrashState::Restoring { event_id, .. } = entries(&fx)[0].state.clone() else {
        panic!("restoring expected")
    };
    em.clear_failure();
    restore(&cmd_id(CMD), &restore_cmd(&id), &st, &em)
        .await
        .unwrap();
    restore(&cmd_id(CMD), &restore_cmd(&id), &st, &em)
        .await
        .unwrap();
    let ev = restored(&em);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].id.to_string(), event_id);
    assert_eq!(em.sent().len(), base + 1);
}

#[tokio::test]
async fn restore_unknown_entry_is_ignored() {
    let fx = fixture();
    let em = MemoryEmitter::new();
    let out = restore(
        &cmd_id(CMD),
        &restore_cmd("01J9QH2B4C6D8E0F1G3H5J7K9M"),
        &storage_of(&fx),
        &em,
    )
    .await
    .unwrap();
    assert_eq!(out, RestoreOutcome::Ignored);
    assert!(em.sent().is_empty());
}

#[tokio::test]
async fn purge_single_and_all_delete_files_and_report_each() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, true).await;
    fx.put(&format!("duplicates/{VID}/original.mkv"), "dup");
    discard_duplicate(&cmd_id(CMD), &resolve("discard"), &st, &em)
        .await
        .unwrap();
    let all = entries(&fx);
    assert_eq!(all.len(), 3);
    let first = &list[0];
    let n = purge(&cmd_id(CMD2), &purge_ids(&[&first.trash_id]), &st, &em)
        .await
        .unwrap();
    assert_eq!(n.purged, std::slice::from_ref(&first.trash_id));
    assert!(!fx.exists(&first.path));
    // Repeat: nothing is deleted, the confirmation is sent again.
    let sent = em.sent().len();
    let again = purge(&cmd_id(CMD2), &purge_ids(&[&first.trash_id]), &st, &em)
        .await
        .unwrap();
    assert!(again.purged.is_empty());
    assert_eq!(again.reemitted, std::slice::from_ref(&first.trash_id));
    assert_eq!(em.sent().len(), sent + 1);
    let n = purge(&cmd_id(CMD2), &purge_all(), &st, &em).await.unwrap();
    assert_eq!(n.purged.len(), 2);
    assert_eq!(
        n.already_purged, 1,
        "all does not re-send for purged entries"
    );
    for e in &all {
        assert!(!fx.exists(&e.path), "{}", e.path);
    }
    assert!(
        !fx.exists(&format!("trash/{VID}")),
        "empty folders are tidied"
    );
    let purged: Vec<_> = em
        .sent()
        .into_iter()
        .filter(|e| matches!(e.event, SortEvent::Purged(_)))
        .collect();
    assert_eq!(purged.len(), 4, "3 purged + 1 re-sent");
    assert_valid(&purged);
    for e in &purged {
        let SortEvent::Purged(p) = &e.event else {
            unreachable!()
        };
        let src = all
            .iter()
            .find(|a| a.trash_id == p.trash_id.as_str())
            .unwrap();
        assert_eq!(p.path.as_str(), src.path);
        assert_eq!(p.size_bytes, src.size_bytes);
    }
    assert!(
        entries(&fx)
            .iter()
            .all(|e| matches!(e.state, TrashState::Purged { .. }))
    );
}

#[tokio::test]
async fn purge_resumes_after_crash_with_same_event_id_and_missing_file() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, false).await;
    let e = &list[0];
    em.fail_after(0);
    assert!(
        purge(&cmd_id(CMD), &purge_ids(&[&e.trash_id]), &st, &em)
            .await
            .is_err()
    );
    assert!(!fx.exists(&e.path), "file is already deleted");
    let TrashState::Purging { event_id } = entries(&fx)[0].state.clone() else {
        panic!("purging expected")
    };
    em.clear_failure();
    assert_eq!(
        purge(&cmd_id(CMD), &purge_ids(&[&e.trash_id]), &st, &em)
            .await
            .unwrap()
            .purged
            .len(),
        1
    );
    let last = em.sent().pop().unwrap();
    assert_eq!(last.id.to_string(), event_id);
    assert_eq!(last.event.event_type(), "trash.purged");
}

#[tokio::test]
async fn purge_refuses_paths_outside_trash_and_deletes_nothing() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, false).await;
    fx.put("library/jkl/Lena Muster/Keep.mp4", "keep");
    fx.put("trash/.index/precious.txt", "keep");
    let index = TrashIndex::new(&st);
    for bad in [
        "library/jkl/Lena Muster/Keep.mp4",
        "trash/.index/precious.txt",
        "trash/x",
    ] {
        let mut e = list[0].clone();
        e.path = bad.to_owned();
        index.save(&e).unwrap();
        let err = purge(&cmd_id(CMD), &purge_ids(&[&e.trash_id]), &st, &em)
            .await
            .unwrap_err();
        assert!(err.is_permanent(), "{bad}: {err:?}");
        assert_eq!(fx.read("library/jkl/Lena Muster/Keep.mp4"), "keep");
        assert_eq!(fx.read("trash/.index/precious.txt"), "keep");
        assert_eq!(
            index.load(&e.trash_id).unwrap().unwrap().state,
            TrashState::InTrash
        );
    }
    assert!(!types(&em).contains(&"trash.purged"));
}

#[tokio::test]
async fn purge_needs_exactly_one_selector() {
    let fx = fixture();
    let em = MemoryEmitter::new();
    let cmd: TrashPurgeV1 = TrashPurgeV1 {
        all: None,
        requested_by: "tester".try_into().unwrap(),
        trash_ids: None,
    };
    let err = purge(&cmd_id(CMD), &cmd, &storage_of(&fx), &em)
        .await
        .unwrap_err();
    assert!(err.is_permanent());
}

#[tokio::test]
async fn auto_purge_removes_only_old_entries() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, true).await;
    let index = TrashIndex::new(&st);
    let now = 10 * 86_400;
    let (old, young) = (&list[0], &list[1]);
    let mut o = old.clone();
    o.added_at = now - 86_400; // exactly one day
    index.save(&o).unwrap();
    let mut y = young.clone();
    y.added_at = now - 86_399;
    index.save(&y).unwrap();
    assert_eq!(auto_purge(&st, &em, 1, now).await.unwrap(), 1);
    assert!(!fx.exists(&old.path));
    assert!(fx.exists(&young.path));
    assert_eq!(auto_purge(&st, &em, 1, now).await.unwrap(), 0);
    assert_eq!(auto_purge(&st, &em, 1, now + 86_400).await.unwrap(), 1);
    assert!(!fx.exists(&young.path));
}

#[tokio::test]
async fn migrate_legacy_rebuilds_index_from_sort_markers() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, true).await;
    assert_eq!(migrate_legacy(&st).unwrap(), 0, "index is complete");
    fs::remove_dir_all(fx.root.join("trash/.index")).unwrap();
    assert_eq!(migrate_legacy(&st).unwrap(), 2);
    let mut got: Vec<_> = entries(&fx)
        .into_iter()
        .map(|e| (e.trash_id, e.kind, e.path))
        .collect();
    let mut want: Vec<_> = list
        .into_iter()
        .map(|e| (e.trash_id, e.kind, e.path))
        .collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    // Purged files are not resurrected.
    purge(&cmd_id(CMD), &purge_all(), &st, &em).await.unwrap();
    fs::remove_dir_all(fx.root.join("trash/.index")).unwrap();
    assert_eq!(migrate_legacy(&st).unwrap(), 0);
}

fn purged_events(em: &MemoryEmitter) -> Vec<SortEnvelope> {
    em.sent()
        .into_iter()
        .filter(|e| matches!(e.event, SortEvent::Purged(_)))
        .collect()
}

#[tokio::test]
async fn purge_unknown_id_reports_unknown() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let id = "01JD7X0000000000000000009Z";
    let report = purge(&cmd_id(CMD), &purge_ids(&[id]), &st, &em)
        .await
        .unwrap();
    assert_eq!(report.skipped, [(id.to_owned(), PurgeSkip::Unknown)]);
    assert_eq!(report.confirmed(), 0);
    assert!(em.sent().is_empty());
}

#[tokio::test]
async fn purge_already_purged_reemits_with_same_event_id() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, false).await;
    let e = &list[0];
    purge(&cmd_id(CMD), &purge_ids(&[&e.trash_id]), &st, &em)
        .await
        .unwrap();
    let first = purged_events(&em);
    assert_eq!(first.len(), 1);
    // A file that appeared again at the old path must not be touched by the re-send.
    fx.put(&e.path, "bystander");
    let report = purge(&cmd_id(CMD2), &purge_ids(&[&e.trash_id]), &st, &em)
        .await
        .unwrap();
    assert_eq!(report.reemitted, std::slice::from_ref(&e.trash_id));
    let all = purged_events(&em);
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].id, first[0].id, "same event id");
    assert_eq!(all[1].event, first[0].event);
    assert_valid(&all);
    assert_eq!(fx.read(&e.path), "bystander", "no file operation");
}

#[tokio::test]
async fn purge_restored_entry_is_skipped() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let list = placed_with_trash(&fx, &em, false).await;
    let e = &list[0];
    restore(&cmd_id(CMD), &restore_cmd(&e.trash_id), &st, &em)
        .await
        .unwrap();
    let restored_to = fx.root.join(&e.path);
    assert!(!restored_to.exists());
    let report = purge(&cmd_id(CMD2), &purge_ids(&[&e.trash_id]), &st, &em)
        .await
        .unwrap();
    assert_eq!(report.skipped, [(e.trash_id.clone(), PurgeSkip::Restored)]);
    assert!(purged_events(&em).is_empty());
    let all = purge(&cmd_id(CMD2), &purge_all(), &st, &em).await.unwrap();
    assert_eq!(all.confirmed(), 0);
    assert_eq!(all.skipped, [(e.trash_id.clone(), PurgeSkip::Restored)]);
}

#[tokio::test]
async fn purge_file_entry_original_and_reject() {
    let em = MemoryEmitter::new();
    let fx = sort_reject_fx(&em).await;
    let st = storage_of(&fx);
    let path = format!("rejected/{VID}/out.mp4");
    trash_reject(&cmd_id(CMD), &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    let list = entries(&fx);
    assert_eq!(list.len(), 2);
    fx.put("library/jkl/Keep.mp4", "keep");
    let ids: Vec<&str> = list.iter().map(|e| e.trash_id.as_str()).collect();
    let report = purge(&cmd_id(CMD2), &purge_ids(&ids), &st, &em)
        .await
        .unwrap();
    assert_eq!(report.purged.len(), 2);
    for e in &list {
        assert!(!fx.exists(&e.path), "{}", e.path);
    }
    assert!(!fx.exists(&format!("trash/{VID}")), "empty folders tidied");
    assert_eq!(fx.read("library/jkl/Keep.mp4"), "keep");
    let events = purged_events(&em);
    assert_eq!(events.len(), 2);
    assert_valid(&events);
    for ev in &events {
        let SortEvent::Purged(p) = &ev.event else {
            unreachable!()
        };
        let src = list
            .iter()
            .find(|a| a.trash_id == p.trash_id.as_str())
            .unwrap();
        assert_eq!(p.path.as_str(), src.path);
        assert_eq!(p.size_bytes, src.size_bytes);
        assert_eq!(p.video_id.as_ref().unwrap().0.as_str(), VID);
    }
}

#[tokio::test]
async fn auto_purge_does_not_reemit_purged() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    placed_with_trash(&fx, &em, false).await;
    purge(&cmd_id(CMD), &purge_all(), &st, &em).await.unwrap();
    let sent = em.sent().len();
    assert_eq!(auto_purge(&st, &em, 0, u64::MAX / 2).await.unwrap(), 0);
    assert_eq!(em.sent().len(), sent);
}

fn reject_cmd(path: &str) -> RejectTrashV1 {
    serde_json::from_value(json!({ "path": path, "requested_by": "tester", "video_id": VID }))
        .unwrap()
}

#[tokio::test]
async fn trash_reject_moves_file_and_restore_brings_it_back() {
    for original in [
        format!("rejected/{VID}/original.mkv"),
        format!("work/{VID}/original.mkv"),
    ] {
        let fx = fixture();
        fx.put(&original, "bad");
        let (st, em) = (storage_of(&fx), MemoryEmitter::new());
        let c = cmd_id(CMD);
        let out = trash_reject(&c, &reject_cmd(&original), &st, &em)
            .await
            .unwrap();
        assert!(matches!(out, RejectOutcome::Trashed { .. }));
        assert!(!fx.exists(&original));
        assert_eq!(fx.read(&format!("trash/{VID}/reject/original.mkv")), "bad");
        assert_eq!(types(&em), ["trash.added"]);
        let first = em.sent();
        assert_valid(&first);
        let SortEvent::TrashAdded(t) = &first[0].event else {
            panic!()
        };
        assert_eq!(t.kind, TrashKind::Reject);
        assert_eq!(t.original_path.as_str(), original);
        assert_eq!(t.size_bytes, 3);
        assert_eq!(first[0].causation_id, c);

        let id = entries(&fx)[0].trash_id.clone();
        restore(&cmd_id(CMD2), &restore_cmd(&id), &st, &em)
            .await
            .unwrap();
        assert_eq!(fx.read(&original), "bad");
        assert!(!fx.exists(&format!("trash/{VID}")));
        assert_eq!(types(&em), ["trash.added", "trash.restored"]);
    }
}

#[tokio::test]
async fn trash_reject_twice_does_not_move_twice() {
    let fx = fixture();
    let path = format!("rejected/{VID}/original.mkv");
    fx.put(&path, "bad");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let c = cmd_id(CMD);
    trash_reject(&c, &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    let first = em.sent();
    // Same command again, and a new command for the already trashed file: no-ops.
    trash_reject(&c, &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    let out = trash_reject(&cmd_id(CMD2), &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    assert_eq!(out, RejectOutcome::Missing);
    assert_eq!(em.sent(), first);
    assert_eq!(entries(&fx).len(), 1);
    assert_eq!(fx.read(&format!("trash/{VID}/reject/original.mkv")), "bad");
}

#[tokio::test]
async fn trash_reject_resumes_with_same_event_id() {
    let fx = fixture();
    let path = format!("rejected/{VID}/original.mkv");
    fx.put(&path, "bad");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    em.fail_after(0);
    assert!(
        trash_reject(&cmd_id(CMD), &reject_cmd(&path), &st, &em)
            .await
            .is_err()
    );
    // Moved and indexed, event not yet sent.
    assert!(fx.exists(&format!("trash/{VID}/reject/original.mkv")));
    let event_id = entries(&fx)[0].added_event_id.clone();
    em.clear_failure();
    // Redelivery under a different command id still resumes the pending entry.
    trash_reject(&cmd_id(CMD2), &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    let sent = em.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].id.to_string(), event_id);
    assert_eq!(entries(&fx).len(), 1);
}

#[tokio::test]
async fn trash_reject_outside_rejected_and_work_is_permanent() {
    let fx = fixture();
    let path = format!("library/jkl/{VID}.mp4");
    fx.put(&path, "keep");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let err = trash_reject(&cmd_id(CMD), &reject_cmd(&path), &st, &em)
        .await
        .unwrap_err();
    assert!(err.is_permanent(), "{err:?}");
    assert_eq!(fx.read(&path), "keep");
    assert!(em.sent().is_empty() && entries(&fx).is_empty());
}

#[tokio::test]
async fn trash_reject_missing_file_is_ignored() {
    let fx = fixture();
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    let out = trash_reject(
        &cmd_id(CMD),
        &reject_cmd(&format!("rejected/{VID}/original.mkv")),
        &st,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(out, RejectOutcome::Missing);
    assert!(em.sent().is_empty() && entries(&fx).is_empty());
}

// ---- Sort reject: the original travels along (#212) -----------------------------------

async fn sort_reject_fx(em: &MemoryEmitter) -> crate::library::tests::Fx {
    use crate::naming::SorterConfig;
    let mut fx = fixture();
    fx.env.config = std::sync::Arc::new(SorterConfig {
        unorganized_fallback: false,
        ..SorterConfig::default()
    });
    fx.stage("mp4");
    let inp = input(verify("irgendein video.mkv", None, "mp4", false), None);
    place(&inp, &fx.env, &NoRemux, em).await.unwrap();
    assert!(fx.exists(&format!("rejected/{VID}/out.mp4")));
    fx
}

#[tokio::test]
async fn trash_of_sort_reject_takes_the_original_as_second_entry() {
    let em = MemoryEmitter::new();
    let fx = sort_reject_fx(&em).await;
    let st = storage_of(&fx);
    let path = format!("rejected/{VID}/out.mp4");
    let out = trash_reject(&cmd_id(CMD), &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    assert!(matches!(out, RejectOutcome::Trashed { .. }));
    assert_eq!(fx.read(&format!("trash/{VID}/reject/out.mp4")), "encoded");
    assert_eq!(
        fx.read(&format!("trash/{VID}/original/original.mkv")),
        "original"
    );
    assert!(!fx.exists(&format!("work/{VID}/original.mkv")));
    assert_eq!(types(&em), ["video.rejected", "trash.added", "trash.added"]);
    let kinds: Vec<_> = em
        .sent()
        .iter()
        .filter_map(|e| match &e.event {
            SortEvent::TrashAdded(t) => Some(t.kind),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, [TrashKind::Reject, TrashKind::Original]);
    assert_valid(&em.sent());
    assert_eq!(entries(&fx).len(), 2);

    // Redelivery moves and sends nothing again.
    let (files, sent) = (entries(&fx), em.sent());
    trash_reject(&cmd_id(CMD), &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    assert_eq!(em.sent(), sent);
    assert_eq!(entries(&fx).len(), files.len());

    // Both entries restore on their own.
    for e in entries(&fx) {
        restore(&cmd_id(CMD2), &restore_cmd(&e.trash_id), &st, &em)
            .await
            .unwrap();
    }
    assert_eq!(fx.read(&path), "encoded");
    assert_eq!(fx.read(&format!("work/{VID}/original.mkv")), "original");
}

#[tokio::test]
async fn trash_of_sort_reject_with_missing_original_still_trashes_the_reject() {
    let em = MemoryEmitter::new();
    let fx = sort_reject_fx(&em).await;
    fs::remove_file(fx.root.join(format!("work/{VID}/original.mkv"))).unwrap();
    let st = storage_of(&fx);
    let path = format!("rejected/{VID}/out.mp4");
    trash_reject(&cmd_id(CMD), &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    assert_eq!(entries(&fx).len(), 1);
    assert_eq!(types(&em), ["video.rejected", "trash.added"]);
}

#[tokio::test]
async fn trash_of_other_reject_stays_a_single_entry() {
    let fx = fixture();
    fx.put(&format!("work/{VID}/original.mkv"), "bad");
    fx.put(&format!("staging/{VID}/other.txt"), "x");
    let (st, em) = (storage_of(&fx), MemoryEmitter::new());
    trash_reject(
        &cmd_id(CMD),
        &reject_cmd(&format!("work/{VID}/original.mkv")),
        &st,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(entries(&fx).len(), 1);
    assert_eq!(types(&em), ["trash.added"]);
}

#[tokio::test]
async fn trash_of_v07_sort_reject_moves_only_the_reject_file() {
    use crate::naming::SorterConfig;
    let em = MemoryEmitter::new();
    let mut fx = fixture();
    fx.env.config = std::sync::Arc::new(SorterConfig {
        unorganized_fallback: false,
        ..SorterConfig::default()
    });
    fx.put(&format!("work/{VID}/original.mkv"), "original");
    let r = request("irgendein video.mkv", "mkv", "matroska,webm", true, false);
    place(&request_input(r, None), &fx.env, &NoRemux, &em)
        .await
        .unwrap();
    let path = format!("rejected/{VID}/original.mkv");
    assert!(fx.exists(&path));

    let st = storage_of(&fx);
    trash_reject(&cmd_id(CMD), &reject_cmd(&path), &st, &em)
        .await
        .unwrap();
    assert_eq!(
        fx.read(&format!("trash/{VID}/reject/original.mkv")),
        "original"
    );
    assert_eq!(types(&em), ["video.rejected", "trash.added"]);
    assert_eq!(entries(&fx).len(), 1);
    assert!(!fx.files().iter().any(|f| f.starts_with("library/")));
}
