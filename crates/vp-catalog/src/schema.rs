//! Database schema and migrations.
//!
//! Migrations are applied in order and tracked with `PRAGMA user_version`. Never edit a
//! migration that has been released; append a new one instead.

use rusqlite::Connection;

use crate::DbError;

/// Migration scripts; index + 1 = schema version.
const MIGRATIONS: &[&str] = &[
    // 1: initial v2 schema.
    r#"
CREATE TABLE settings (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,              -- JSON
    updated_at  TEXT NOT NULL
);

CREATE TABLE artists (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL,
    fold_key    TEXT NOT NULL UNIQUE,       -- comparison key (case and accents folded)
    created_at  TEXT NOT NULL
);

CREATE TABLE artist_aliases (
    id          INTEGER PRIMARY KEY,
    alias       TEXT NOT NULL,
    fold_key    TEXT NOT NULL UNIQUE,
    artist_id   INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE
);
CREATE INDEX idx_aliases_artist ON artist_aliases(artist_id);

CREATE TABLE videos (
    id                  INTEGER PRIMARY KEY,
    status              TEXT NOT NULL,
    origin              TEXT NOT NULL,      -- inbox | import
    original_name       TEXT NOT NULL,
    inbox_relpath       TEXT,               -- path below inbox/ at ingest time
    path                TEXT UNIQUE,        -- current logical path of the file
    sha256              TEXT,
    size_bytes          INTEGER,
    probe               TEXT,               -- JSON ProbeInfo
    duration_s          REAL,
    width               INTEGER,
    height              INTEGER,
    video_codec         TEXT,
    hash_profile        TEXT,               -- id of the hash profile of the stored frames
    frame_count         INTEGER,
    hashed_at           TEXT,
    matched_at          TEXT,               -- set when the match job has checked the video
    artist_id           INTEGER REFERENCES artists(id) ON DELETE SET NULL,
    title               TEXT,
    sort_rule           TEXT,               -- separator | artist_list | parent_folder | manual | no_artist | unorganized | imported
    suggested_artist_id INTEGER REFERENCES artists(id) ON DELETE SET NULL,
    replaced_by         INTEGER REFERENCES videos(id),
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
CREATE INDEX idx_videos_sha256 ON videos(sha256);
CREATE INDEX idx_videos_status ON videos(status);
CREATE INDEX idx_videos_artist ON videos(artist_id);

CREATE TABLE vpdq_frames (
    video_id      INTEGER NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    frame_number  INTEGER NOT NULL,
    timestamp_s   REAL    NOT NULL,
    quality       INTEGER NOT NULL,
    pdq_hash      BLOB    NOT NULL,         -- 32 bytes
    PRIMARY KEY (video_id, frame_number)
) WITHOUT ROWID;

CREATE TABLE duplicates (
    id                INTEGER PRIMARY KEY,
    video_id          INTEGER NOT NULL REFERENCES videos(id),   -- new file
    existing_id       INTEGER NOT NULL REFERENCES videos(id),   -- existing video
    match_type        TEXT NOT NULL,        -- exact | perceptual | partial
    query_match_pct   REAL,
    target_match_pct  REAL,
    new_is_better     INTEGER,
    comparison        TEXT,                 -- JSON
    thresholds        TEXT,                 -- JSON
    status            TEXT NOT NULL,        -- OPEN | REPLACED | DISCARDED | NOT_DUPLICATE
    created_at        TEXT NOT NULL,
    resolved_at       TEXT
);
CREATE INDEX idx_duplicates_status ON duplicates(status);

CREATE TABLE duplicate_exceptions (
    video_a     INTEGER NOT NULL REFERENCES videos(id),
    video_b     INTEGER NOT NULL REFERENCES videos(id),
    created_at  TEXT NOT NULL,
    PRIMARY KEY (video_a, video_b)
);

CREATE TABLE rejects (
    id          INTEGER PRIMARY KEY,
    video_id    INTEGER REFERENCES videos(id),
    reason      TEXT NOT NULL,
    detail      TEXT,
    path        TEXT,                       -- logical path in rejected/
    status      TEXT NOT NULL,              -- OPEN | RETRIED | TRASHED
    created_at  TEXT NOT NULL,
    resolved_at TEXT
);
CREATE INDEX idx_rejects_status ON rejects(status);

CREATE TABLE trash (
    id             INTEGER PRIMARY KEY,
    video_id       INTEGER REFERENCES videos(id),
    kind           TEXT NOT NULL,           -- duplicate | replaced | reject | remux_original | manual
    original_path  TEXT NOT NULL,
    trash_path     TEXT NOT NULL,
    size_bytes     INTEGER,
    created_at     TEXT NOT NULL,
    restored_at    TEXT,
    purged_at      TEXT
);

CREATE TABLE events (
    id        TEXT PRIMARY KEY,             -- ULID
    video_id  INTEGER,
    type      TEXT NOT NULL,
    time      TEXT NOT NULL,
    data      TEXT NOT NULL                 -- JSON of the whole event
);
CREATE INDEX idx_events_video ON events(video_id, id);
CREATE INDEX idx_events_type ON events(type, id);

CREATE TABLE jobs (
    id                INTEGER PRIMARY KEY,
    kind              TEXT NOT NULL,
    video_id          INTEGER REFERENCES videos(id) ON DELETE CASCADE,
    payload           TEXT NOT NULL DEFAULT '{}',
    state             TEXT NOT NULL,        -- queued | running | done | failed | cancelled
    priority          INTEGER NOT NULL DEFAULT 0,
    attempts          INTEGER NOT NULL DEFAULT 0,
    max_attempts      INTEGER NOT NULL DEFAULT 3,
    run_after         TEXT NOT NULL,
    lease_owner       TEXT,
    lease_expires_at  TEXT,
    last_error        TEXT,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);
CREATE INDEX idx_jobs_ready ON jobs(kind, state, priority DESC, id);
CREATE UNIQUE INDEX idx_jobs_active ON jobs(kind, video_id)
    WHERE state IN ('queued', 'running') AND video_id IS NOT NULL;

CREATE TABLE hash_workers (
    id              TEXT PRIMARY KEY,       -- stable worker id chosen at registration
    name            TEXT NOT NULL,
    token_hash      TEXT,                   -- SHA-256 of the bearer token; NULL for the local worker
    is_local        INTEGER NOT NULL DEFAULT 0,
    enabled         INTEGER NOT NULL DEFAULT 1,
    weight          INTEGER NOT NULL DEFAULT 50,
    max_concurrent  INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    last_seen_at    TEXT,
    info            TEXT                    -- JSON from the last handshake
);
"#,
    // 2: name and parallel jobs of remote workers are kept in sync with the worker.
    r#"
-- Revision of name, weight and max_concurrent; raised on every change. 0 = the worker was
-- added with its id only and its first handshake supplies name and parallel jobs.
ALTER TABLE hash_workers ADD COLUMN settings_rev INTEGER NOT NULL DEFAULT 1;
"#,
    // 3: finished hash jobs per worker, for throughput statistics.
    r#"
CREATE TABLE hash_runs (
    id            INTEGER PRIMARY KEY,
    worker_id     TEXT NOT NULL,
    video_id      INTEGER,
    finished_at   TEXT NOT NULL,
    ok            INTEGER NOT NULL,
    elapsed_s     REAL,                     -- reported by the worker; NULL for failures
    video_s       REAL,                     -- duration of the video
    size_bytes    INTEGER,
    parallel      INTEGER NOT NULL          -- the worker's parallel jobs at the time
);
CREATE INDEX idx_hash_runs_finished ON hash_runs(finished_at);
"#,
    // 4: extensions, their runs, and external data of videos and artists.
    r#"
CREATE TABLE extensions (
    id          TEXT PRIMARY KEY,           -- folder name
    enabled     INTEGER NOT NULL DEFAULT 0,
    config      TEXT NOT NULL DEFAULT '{}', -- JSON object
    state       TEXT,                       -- JSON, returned by the script's last run
    updated_at  TEXT NOT NULL
);

-- One row per entity and extension, so extensions never overwrite each other's data.
CREATE TABLE video_external_data (
    video_id      INTEGER NOT NULL REFERENCES videos(id) ON DELETE CASCADE,
    extension_id  TEXT NOT NULL,
    data          TEXT NOT NULL,            -- JSON object
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (video_id, extension_id)
);
CREATE INDEX idx_video_external_extension ON video_external_data(extension_id);

CREATE TABLE artist_external_data (
    artist_id     INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE,
    extension_id  TEXT NOT NULL,
    data          TEXT NOT NULL,            -- JSON object
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (artist_id, extension_id)
);
CREATE INDEX idx_artist_external_extension ON artist_external_data(extension_id);

CREATE TABLE extension_timers (
    extension_id  TEXT NOT NULL,
    timer_id      TEXT NOT NULL,
    last_run_at   TEXT NOT NULL,            -- or when the timer was first seen
    PRIMARY KEY (extension_id, timer_id)
);

-- Queue and history of script runs.
CREATE TABLE extension_runs (
    id            INTEGER PRIMARY KEY,
    extension_id  TEXT NOT NULL,
    trigger_kind  TEXT NOT NULL,            -- action | timer | hook
    trigger_name  TEXT NOT NULL,            -- action id, timer id or event type
    handler       TEXT NOT NULL,            -- script function
    video_id      INTEGER,                  -- no foreign keys: runs outlive their entity
    artist_id     INTEGER,
    payload       TEXT NOT NULL,            -- JSON: action parameters or the event
    state         TEXT NOT NULL,            -- queued | running | done | failed | cancelled
    attempts      INTEGER NOT NULL DEFAULT 0,
    max_attempts  INTEGER NOT NULL DEFAULT 1,
    run_after     TEXT NOT NULL,
    message       TEXT,                     -- result or error
    log           TEXT NOT NULL DEFAULT '[]', -- JSON array of log lines
    created_at    TEXT NOT NULL,
    started_at    TEXT,
    finished_at   TEXT
);
CREATE INDEX idx_extension_runs_state ON extension_runs(state, run_after);
CREATE INDEX idx_extension_runs_extension ON extension_runs(extension_id, id);
"#,
    // 5: unknown artists are suggested instead of created.
    r#"
-- Artist and title read from the name of an unsorted video whose artist is not in the list.
ALTER TABLE videos ADD COLUMN suggested_artist TEXT;
ALTER TABLE videos ADD COLUMN suggested_title TEXT;
-- Saving the settings page stores every value, including the old default `true`. Drop it, so
-- the new default applies; it can be turned on again.
UPDATE settings SET value = json_remove(value, '$.auto_add_artists_from_separator')
    WHERE key = 'sorter';
"#,
    // 6: library files are named `<Artist> - <Title>` instead of `<Title>`.
    r#"
-- SQL cannot rename files, so the sorter does it: one job per stored video with an artist.
INSERT INTO jobs (kind, video_id, state, max_attempts, run_after, created_at, updated_at)
    SELECT 'rename', id, 'queued', 10, t.now, t.now, t.now
    FROM videos, (SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now') AS now) t
    WHERE status = 'STORED' AND artist_id IS NOT NULL AND path IS NOT NULL
    ORDER BY id;
"#,
];

/// Schema version this build creates.
pub fn current_version() -> i64 {
    MIGRATIONS.len() as i64
}

/// Applies all pending migrations, each in its own transaction.
pub fn migrate(conn: &mut Connection) -> Result<(), DbError> {
    let found: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let supported = current_version();
    if found > supported {
        return Err(DbError::SchemaTooNew { found, supported });
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
        let version = i as i64 + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(version, "applied database migration");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_and_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        migrate(&mut conn).unwrap();
        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, current_version());
    }

    #[test]
    fn stored_settings_get_the_new_artist_default() {
        let mut conn = Connection::open_in_memory().unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|m| m.contains("suggested_title"))
            .unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as i64)
            .unwrap();
        conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES ('sorter', ?1, '')",
            [r#"{"auto_add_artists_from_separator":true,"remux_to_mp4":false}"#],
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let value: String = conn
            .query_row("SELECT value FROM settings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(value, r#"{"remux_to_mp4":false}"#);
    }

    #[test]
    fn stored_videos_with_an_artist_are_queued_for_renaming() {
        let mut conn = Connection::open_in_memory().unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|m| m.contains("'rename'"))
            .unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as i64)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO artists (id, name, fold_key, created_at) VALUES (1, 'A', 'a', '');
             INSERT INTO videos (id, status, origin, original_name, path, artist_id, created_at, \
                                 updated_at) VALUES
                 (1, 'STORED', 'inbox', 'x', 'library/abc/A/x.mp4', 1, '', ''),
                 (2, 'STORED', 'inbox', 'y', 'library/_Ohne Künstler/y.mp4', NULL, '', ''),
                 (3, 'UNORGANIZED', 'inbox', 'z', 'library/_Unsortiert/z.mp4', NULL, '', ''),
                 (4, 'REPLACED', 'inbox', 'w', 'trash/4/w.mp4', 1, '', '');",
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let now = chrono::Utc::now() + chrono::Duration::seconds(1);
        let ready = crate::jobs::ready(&conn, crate::jobs::JobKind::Rename, now, 10).unwrap();
        let videos: Vec<_> = ready.iter().map(|j| j.video_id.unwrap().0).collect();
        assert_eq!(videos, [1]);
    }

    #[test]
    fn refuses_newer_schema() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
        assert!(matches!(
            migrate(&mut conn),
            Err(DbError::SchemaTooNew { found: 999, .. })
        ));
    }
}
