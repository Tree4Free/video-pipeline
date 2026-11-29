//! Backup of `catalog.db` (Issue #48): consistent copy under write load, rebuild from the
//! copy, error handling.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use chrono::Utc;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use vp_catalog::backup::{BackupError, backup_db};
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::{self, migrations};
use vp_catalog::naming::Naming;
use vp_catalog::projection::apply;
use vp_common::generated::Envelope;

fn load_event(n: u64) -> EventRecord {
    EventRecord {
        id: format!("01JF{n:022}"),
        r#type: "service.heartbeat".into(),
        version: 1,
        source: "test".into(),
        time: "2026-11-29T10:00:00.000Z".into(),
        subject: None,
        correlation_id: None,
        causation_id: None,
        data: "{}".into(),
    }
}

fn open_ro(p: &Path) -> Connection {
    Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_during_write_load_is_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.db");
    let (writer, _readers) = db::open(&db_path, 1).unwrap();
    // Committed before the backup starts.
    let before = 200u64;
    writer
        .transaction(move |tx| {
            for n in 0..before {
                events::insert(tx, &load_event(n))?;
            }
            Ok(())
        })
        .await
        .unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicU64::new(before));
    let load = {
        let (w, stop, written) = (writer.clone(), stop.clone(), written.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let n = written.fetch_add(1, Ordering::SeqCst);
                w.call(move |c| events::insert(c, &load_event(n)).map(|_| ()))
                    .await
                    .unwrap();
                tokio::task::yield_now().await;
            }
        })
    };
    // Make sure the load is really running while the copy is made.
    while written.load(Ordering::SeqCst) < before + 20 {
        tokio::task::yield_now().await;
    }

    let out = dir.path().join("backups");
    let (db2, out2) = (db_path.clone(), out.clone());
    let copy = tokio::task::spawn_blocking(move || backup_db(&db2, &out2, Utc::now()))
        .await
        .unwrap()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    load.await.unwrap();

    let name = copy.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("catalog-") && name.ends_with(".db"),
        "{name}"
    );
    let conn = open_ro(&copy);
    let check: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    assert!(count(&conn, "events") >= before as i64);
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    let src_version: i64 = open_ro(&db_path)
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, src_version);
    // No leftovers next to the copy.
    let leftovers: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n != &name)
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    writer.shutdown();
}

fn ingested(n: u64) -> Envelope {
    let path = format!(
        "{}/../../schemas/examples/video.ingested.v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut e: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let vid = format!("01JD7W3K5Q8Z9X2M4N6P8R{n:04}");
    e["id"] = json!(format!("01JF{n:022}"));
    e["subject"] = json!(format!("video/{vid}"));
    e["correlation_id"] = json!(vid);
    e["data"]["video_id"] = json!(vid);
    e["data"]["path"] = json!(format!("work/{vid}/original.mkv"));
    e["data"]["inbox_relpath"] = json!(format!("in/{n}.mkv"));
    serde_json::from_value(e).unwrap()
}

#[test]
fn backup_can_be_rebuilt_from_events() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.db");
    {
        let (writer, _r) = db::open(&db_path, 1).unwrap();
        writer
            .call_blocking(|conn| {
                for n in 0..3 {
                    apply(conn, &ingested(n), &Naming::default())
                        .map_err(|e| db::DbError::Task(e.to_string()))?;
                }
                Ok(())
            })
            .unwrap();
        writer.shutdown();
    }
    let copy = backup_db(&db_path, &dir.path().join("b"), Utc::now()).unwrap();
    assert_eq!(count(&open_ro(&copy), "videos"), 3);

    // Restore into a new location, wipe the projection and rebuild it from `events`.
    let restored = dir.path().join("restored.db");
    std::fs::copy(&copy, &restored).unwrap();
    {
        let conn = Connection::open(&restored).unwrap();
        conn.execute_batch("DELETE FROM videos").unwrap();
        assert_eq!(count(&conn, "videos"), 0);
    }
    vp_catalog::server::rebuild_from_cli(&restored, None).unwrap();
    let conn = open_ro(&restored);
    assert_eq!(count(&conn, "videos"), 3);
    assert_eq!(count(&conn, "events"), 3);
    let _ = migrations::migrate; // schema is current: open() migrates without error
    drop(conn);
    let (w, _r) = db::open(&restored, 1).unwrap();
    w.shutdown();
}

#[test]
fn unwritable_target_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.db");
    let (w, _r) = db::open(&db_path, 1).unwrap();
    w.shutdown();
    // The target "directory" is a regular file.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let err = backup_db(&db_path, &blocker.join("sub"), Utc::now()).unwrap_err();
    assert!(matches!(err, BackupError::Io { .. }), "{err}");
}

#[test]
fn missing_source_is_an_error_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("b");
    let err = backup_db(&dir.path().join("nope.db"), &out, Utc::now()).unwrap_err();
    assert!(matches!(err, BackupError::Sqlite(_)), "{err}");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
}

#[test]
fn aborted_backup_leaves_only_a_tmp_file() {
    let dir = tempfile::tempdir().unwrap();
    // Not a SQLite file: the copy starts (tmp is created) and fails midway.
    let bogus = dir.path().join("catalog.db");
    std::fs::write(&bogus, vec![0x42u8; 8192]).unwrap();
    let out = dir.path().join("b");
    assert!(backup_db(&bogus, &out, Utc::now()).is_err());
    let names: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        names.iter().all(|n| n.ends_with(".tmp")),
        "no final file expected: {names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("catalog-") && n.ends_with(".db"))
    );
}
