//! Daily backups of `catalog.db` and the KV bucket `vp-config` (Design-Doc 11.1).
//!
//! - `catalog.db` is copied with the SQLite online backup API from a separate read-only
//!   connection (WAL: the writer is not blocked), verified with `PRAGMA integrity_check`,
//!   fsynced and only then renamed to its final name. A half-written backup never carries
//!   the final name.
//! - `vp-config` is dumped as one JSON object `{ "<key>": <value> }`.
//! - [`rotate`] keeps the newest N files per kind.
//!
//! Note on the "pipeline never deletes files" rule: rotation only touches the backup files
//! this module wrote itself (exact name patterns, plus stale `*.tmp` leftovers). It never
//! touches media or any other file in the directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use async_nats::jetstream;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

/// Delay before the first scheduled run after start-up.
pub const FIRST_RUN_DELAY: Duration = Duration::from_secs(5 * 60);
/// Leftover `*.tmp` files are removed by [`rotate`] once they are older than this.
pub const STALE_TMP_AGE: Duration = Duration::from_secs(3600);

const DB_PREFIX: &str = "catalog-";
const DB_SUFFIX: &str = ".db";
const CONFIG_PREFIX: &str = "vp-config-";
const CONFIG_SUFFIX: &str = ".json";
const TS_FORMAT: &str = "%Y%m%dT%H%M%SZ";
const TS_LEN: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("integrity check of the backup failed: {0}")]
    Integrity(String),
    #[error("nats: {0}")]
    Nats(String),
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> BackupError + '_ {
    move |source| BackupError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Settings of the scheduled backup.
#[derive(Debug, Clone)]
pub struct BackupConfig {
    pub dir: PathBuf,
    pub keep: usize,
    pub interval: Duration,
}

fn timestamp(now: DateTime<Utc>) -> String {
    now.format(TS_FORMAT).to_string()
}

fn fsync_file(path: &Path) -> Result<(), BackupError> {
    fs::File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(io_err(path))
}

/// Best effort: make the rename durable.
fn fsync_dir(dir: &Path) {
    if let Ok(f) = fs::File::open(dir) {
        let _ = f.sync_all();
    }
}

/// Writes a consistent copy of `db` to `dir/catalog-<ts>.db` and returns its path.
pub fn backup_db(db: &Path, dir: &Path, now: DateTime<Utc>) -> Result<PathBuf, BackupError> {
    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let final_path = dir.join(format!("{DB_PREFIX}{}{DB_SUFFIX}", timestamp(now)));
    let tmp_path = dir.join(format!("{DB_PREFIX}{}{DB_SUFFIX}.tmp", timestamp(now)));
    // A tmp file from an aborted run of the same second would break the copy.
    if tmp_path.exists() {
        fs::remove_file(&tmp_path).map_err(io_err(&tmp_path))?;
    }

    let src = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    src.busy_timeout(crate::db::BUSY_TIMEOUT)?;
    let mut dst = Connection::open(&tmp_path)?;
    {
        let backup = Backup::new(&src, &mut dst)?;
        backup.run_to_completion(100, Duration::from_millis(10), None)?;
    }
    // Make the copy self-contained (no -wal/-shm companions) before verifying it.
    let mode: String = dst.pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))?;
    tracing::debug!(journal_mode = %mode, "backup copy journal mode");
    let check: String = dst.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(BackupError::Integrity(check));
    }
    dst.close().map_err(|(_, e)| e)?;
    drop(src);
    fsync_file(&tmp_path)?;
    fs::rename(&tmp_path, &final_path).map_err(io_err(&final_path))?;
    fsync_dir(dir);
    Ok(final_path)
}

/// Pure serialisation of the bucket content: `{ "<key>": <JSON value> }`. Values that are
/// not valid JSON are stored as strings so nothing is lost silently.
pub fn config_dump(entries: impl IntoIterator<Item = (String, Vec<u8>)>) -> Value {
    let mut map = Map::new();
    for (key, raw) in entries {
        let value = serde_json::from_slice(&raw)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
        map.insert(key, value);
    }
    Value::Object(map)
}

/// Reads all keys of `vp-config` and writes `dir/vp-config-<ts>.json`. A missing bucket
/// yields an empty object and a warning.
pub async fn export_config(
    js: &jetstream::Context,
    dir: &Path,
    now: DateTime<Utc>,
) -> Result<PathBuf, BackupError> {
    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut entries = Vec::new();
    match js.get_key_value(vp_common::config::BUCKET).await {
        Err(e) => {
            tracing::warn!(bucket = vp_common::config::BUCKET, error = %e, "KV bucket not available, exporting empty config");
        }
        Ok(store) => {
            let mut keys = store
                .keys()
                .await
                .map_err(|e| BackupError::Nats(e.to_string()))?;
            let mut names = Vec::new();
            while let Some(k) = keys.next().await {
                names.push(k.map_err(|e| BackupError::Nats(e.to_string()))?);
            }
            for key in names {
                if let Some(v) = store
                    .get(key.clone())
                    .await
                    .map_err(|e| BackupError::Nats(e.to_string()))?
                {
                    entries.push((key, v.to_vec()));
                }
            }
        }
    }
    let body = serde_json::to_vec_pretty(&config_dump(entries))
        .map_err(|e| BackupError::Nats(e.to_string()))?;
    let ts = timestamp(now);
    let final_path = dir.join(format!("{CONFIG_PREFIX}{ts}{CONFIG_SUFFIX}"));
    let tmp_path = dir.join(format!("{CONFIG_PREFIX}{ts}{CONFIG_SUFFIX}.tmp"));
    fs::write(&tmp_path, body).map_err(io_err(&tmp_path))?;
    fsync_file(&tmp_path)?;
    fs::rename(&tmp_path, &final_path).map_err(io_err(&final_path))?;
    fsync_dir(dir);
    Ok(final_path)
}

/// True if `name` is exactly `<prefix><YYYYMMDDTHHMMSSZ><suffix>`.
fn matches_pattern(name: &str, prefix: &str, suffix: &str) -> bool {
    let Some(rest) = name
        .strip_prefix(prefix)
        .and_then(|r| r.strip_suffix(suffix))
    else {
        return false;
    };
    let b = rest.as_bytes();
    rest.len() == TS_LEN
        && b[8] == b'T'
        && b[15] == b'Z'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 8 || i == 15 || c.is_ascii_digit())
}

/// Keeps the `keep` newest `catalog-*.db` and `vp-config-*.json` and removes the rest, plus
/// `*.tmp` leftovers older than [`STALE_TMP_AGE`]. Other files are never touched.
/// Returns the removed paths.
pub fn rotate(dir: &Path, keep: usize) -> Result<Vec<PathBuf>, BackupError> {
    rotate_at(dir, keep, SystemTime::now())
}

fn rotate_at(dir: &Path, keep: usize, now: SystemTime) -> Result<Vec<PathBuf>, BackupError> {
    let mut dbs = BTreeMap::new();
    let mut configs = BTreeMap::new();
    let mut stale = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_err(dir))? {
        let entry = entry.map_err(io_err(dir))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if matches_pattern(&name, DB_PREFIX, DB_SUFFIX) {
            dbs.insert(name, path);
        } else if matches_pattern(&name, CONFIG_PREFIX, CONFIG_SUFFIX) {
            configs.insert(name, path);
        } else if let Some(base) = name.strip_suffix(".tmp")
            && (matches_pattern(base, DB_PREFIX, DB_SUFFIX)
                || matches_pattern(base, CONFIG_PREFIX, CONFIG_SUFFIX))
        {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age > STALE_TMP_AGE);
            if old {
                stale.push(path);
            }
        }
    }
    let mut removed = Vec::new();
    // Names embed the timestamp, so the lexicographic order is the chronological one.
    for group in [dbs, configs] {
        let excess = group.len().saturating_sub(keep);
        removed.extend(group.into_values().take(excess));
    }
    removed.extend(stale);
    for p in &removed {
        fs::remove_file(p).map_err(io_err(p))?;
    }
    Ok(removed)
}

/// One full run: DB copy, config export, rotation. Config export errors do not discard the
/// DB backup; the first error is returned after all steps ran.
pub async fn run_once(
    cfg: &BackupConfig,
    db: &Path,
    js: Option<&jetstream::Context>,
) -> Result<(), BackupError> {
    let started = Instant::now();
    let now = Utc::now();
    let (db_path, dir) = (db.to_path_buf(), cfg.dir.clone());
    let db_result = tokio::task::spawn_blocking(move || backup_db(&db_path, &dir, now))
        .await
        .map_err(|e| BackupError::Nats(format!("backup task: {e}")))?;
    let mut first_err = None;
    let mut size = 0;
    match &db_result {
        Ok(p) => size = fs::metadata(p).map(|m| m.len()).unwrap_or(0),
        Err(e) => tracing::error!(error = %e, "catalog.db backup failed"),
    }
    if let Err(e) = db_result {
        first_err = Some(e);
    }
    if let Some(js) = js
        && let Err(e) = export_config(js, &cfg.dir, now).await
    {
        tracing::error!(error = %e, "config export failed");
        first_err.get_or_insert(e);
    }
    // Rotate only after a successful DB copy, so a failing backup never eats the old ones.
    if first_err.is_none() {
        let (dir, keep) = (cfg.dir.clone(), cfg.keep);
        let removed = tokio::task::spawn_blocking(move || rotate(&dir, keep))
            .await
            .map_err(|e| BackupError::Nats(format!("rotate task: {e}")))??;
        tracing::info!(
            dir = %cfg.dir.display(),
            size_bytes = size,
            duration_ms = started.elapsed().as_millis() as u64,
            rotated = removed.len(),
            "backup finished"
        );
    }
    first_err.map_or(Ok(()), Err)
}

/// Starts the scheduler: first run after [`FIRST_RUN_DELAY`], then every `cfg.interval`.
/// Errors are logged and never stop the service.
pub fn spawn(
    cfg: BackupConfig,
    db: PathBuf,
    js: Option<jetstream::Context>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut delay = FIRST_RUN_DELAY;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            if let Err(e) = run_once(&cfg, &db, js.as_ref()).await {
                tracing::error!(error = %e, "scheduled backup failed");
            }
            delay = cfg.interval;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::fs::File;

    fn touch(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        File::create(&p).unwrap();
        p
    }

    #[test]
    fn timestamp_format_and_sorting() {
        let a = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        let b = Utc.with_ymd_and_hms(2026, 11, 2, 3, 4, 5).unwrap();
        assert_eq!(timestamp(a), "20260102T030405Z");
        assert!(timestamp(a) < timestamp(b));
        assert!(matches_pattern(
            "catalog-20260102T030405Z.db",
            DB_PREFIX,
            DB_SUFFIX
        ));
    }

    #[test]
    fn pattern_rejects_foreign_names() {
        for n in [
            "catalog-20260102T030405Z.db.bak",
            "catalog-2026.db",
            "catalog-20260102T030405Z.db-wal",
            "catalog-2026010XT030405Z.db",
            "notes.db",
        ] {
            assert!(!matches_pattern(n, DB_PREFIX, DB_SUFFIX), "{n}");
        }
    }

    #[test]
    fn rotate_keeps_newest_and_ignores_foreign_files() {
        let d = tempfile::tempdir().unwrap();
        for day in 1..=5 {
            touch(d.path(), &format!("catalog-2026010{day}T000000Z.db"));
            touch(d.path(), &format!("vp-config-2026010{day}T000000Z.json"));
        }
        touch(d.path(), "README.txt");
        touch(d.path(), "catalog-manual.db");
        let removed = rotate(d.path(), 2).unwrap();
        assert_eq!(removed.len(), 6);
        let mut left: Vec<_> = fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "README.txt",
                "catalog-20260104T000000Z.db",
                "catalog-20260105T000000Z.db",
                "catalog-manual.db",
                "vp-config-20260104T000000Z.json",
                "vp-config-20260105T000000Z.json",
            ]
        );
    }

    #[test]
    fn rotate_keep_larger_than_count_removes_nothing() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), "catalog-20260101T000000Z.db");
        assert!(rotate(d.path(), 7).unwrap().is_empty());
    }

    #[test]
    fn tmp_files_are_removed_only_when_older_than_one_hour() {
        let d = tempfile::tempdir().unwrap();
        let tmp = touch(d.path(), "catalog-20260101T000000Z.db.tmp");
        let foreign = touch(d.path(), "other.tmp");
        // Fresh: kept.
        assert!(
            rotate_at(d.path(), 5, SystemTime::now())
                .unwrap()
                .is_empty()
        );
        // Two hours later: removed; foreign `.tmp` stays.
        let later = SystemTime::now() + Duration::from_secs(2 * 3600);
        assert_eq!(rotate_at(d.path(), 5, later).unwrap(), vec![tmp.clone()]);
        assert!(!tmp.exists());
        assert!(foreign.exists());
    }

    #[test]
    fn config_dump_format() {
        let v = config_dump([
            ("sorter".to_owned(), br#"{"a":1}"#.to_vec()),
            ("raw".to_owned(), b"not json".to_vec()),
        ]);
        assert_eq!(v["sorter"]["a"], 1);
        assert_eq!(v["raw"], "not json");
        assert_eq!(config_dump([]), serde_json::json!({}));
    }
}
