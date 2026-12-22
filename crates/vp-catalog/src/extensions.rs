//! Settings, timers and runs of extensions.
//!
//! `extension_runs` is both the queue and the history. Runs of one extension never overlap,
//! so a script can keep state between runs without locking.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;
use vp_core::VideoId;
use vp_core::events::Event;
use vp_core::ids::ArtistId;

use crate::{DbError, time};

/// Finished runs kept per extension.
const KEEP_RUNS: i64 = 500;
/// Attempts of a hook run; actions and timers run once.
const HOOK_ATTEMPTS: i64 = 3;

/// Stored settings of an extension.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionRow {
    pub id: String,
    pub enabled: bool,
    pub config: Value,
    pub state: Value,
}

impl ExtensionRow {
    /// Settings of an extension that was never enabled or configured.
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            enabled: false,
            config: Value::Object(Default::default()),
            state: Value::Null,
        }
    }
}

fn json_err(e: serde_json::Error) -> rusqlite::Error {
    parse_err(e.to_string())
}

fn parse_err(msg: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, msg.into())
}

fn extension_from_row(r: &Row<'_>) -> Result<ExtensionRow, rusqlite::Error> {
    let config: String = r.get(2)?;
    let state: Option<String> = r.get(3)?;
    Ok(ExtensionRow {
        id: r.get(0)?,
        enabled: r.get(1)?,
        config: serde_json::from_str(&config).map_err(json_err)?,
        state: match state {
            Some(s) => serde_json::from_str(&s).map_err(json_err)?,
            None => Value::Null,
        },
    })
}

/// Settings of every extension that has any.
pub fn list(conn: &Connection) -> Result<Vec<ExtensionRow>, DbError> {
    let mut stmt =
        conn.prepare_cached("SELECT id, enabled, config, state FROM extensions ORDER BY id")?;
    let rows = stmt.query_map([], extension_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Settings of an extension; defaults if there are none.
pub fn get(conn: &Connection, id: &str) -> Result<ExtensionRow, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, enabled, config, state FROM extensions WHERE id = ?1",
            [id],
            extension_from_row,
        )
        .optional()?
        .unwrap_or_else(|| ExtensionRow::new(id)))
}

/// Switches an extension on or off. Its timers start over. Switching off cancels queued runs.
pub fn set_enabled(conn: &Connection, id: &str, enabled: bool) -> Result<(), DbError> {
    let now = time::now();
    conn.execute(
        "INSERT INTO extensions (id, enabled, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(id) DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at",
        params![id, enabled, now],
    )?;
    conn.execute("DELETE FROM extension_timers WHERE extension_id = ?1", [id])?;
    if !enabled {
        conn.execute(
            "UPDATE extension_runs SET state = 'cancelled', message = 'extension disabled', \
             finished_at = ?2 WHERE extension_id = ?1 AND state = 'queued'",
            params![id, now],
        )?;
    }
    Ok(())
}

pub fn set_config(conn: &Connection, id: &str, config: &Value) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO extensions (id, config, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(id) DO UPDATE SET config = excluded.config, updated_at = excluded.updated_at",
        params![id, serde_json::to_string(config)?, time::now()],
    )?;
    Ok(())
}

pub fn set_state(conn: &Connection, id: &str, state: &Value) -> Result<(), DbError> {
    conn.execute(
        "UPDATE extensions SET state = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, serde_json::to_string(state)?, time::now()],
    )?;
    Ok(())
}

/// Ids of the runs of an extension that are in progress.
pub fn running(conn: &Connection, id: &str) -> Result<Vec<i64>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM extension_runs WHERE extension_id = ?1 AND state = 'running'",
    )?;
    let rows = stmt.query_map([id], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Removes everything stored for an extension: settings, timers, runs and external data.
pub fn forget(conn: &Connection, id: &str) -> Result<(), DbError> {
    let tx = conn.unchecked_transaction()?;
    for sql in [
        "DELETE FROM extensions WHERE id = ?1",
        "DELETE FROM extension_timers WHERE extension_id = ?1",
        "DELETE FROM extension_runs WHERE extension_id = ?1",
        "DELETE FROM video_external_data WHERE extension_id = ?1",
        "DELETE FROM artist_external_data WHERE extension_id = ?1",
    ] {
        tx.execute(sql, [id])?;
    }
    tx.commit()?;
    Ok(())
}

/// When a timer last ran. A timer that is seen for the first time counts from `now`.
pub fn timer_last_run(
    conn: &Connection,
    extension_id: &str,
    timer_id: &str,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, DbError> {
    conn.execute(
        "INSERT OR IGNORE INTO extension_timers (extension_id, timer_id, last_run_at) \
         VALUES (?1, ?2, ?3)",
        params![extension_id, timer_id, time::fmt(now)],
    )?;
    let last: String = conn.query_row(
        "SELECT last_run_at FROM extension_timers WHERE extension_id = ?1 AND timer_id = ?2",
        params![extension_id, timer_id],
        |r| r.get(0),
    )?;
    Ok(time::parse(&last).unwrap_or(now))
}

/// Records that a timer ran at `now`.
pub fn timer_ran(
    conn: &Connection,
    extension_id: &str,
    timer_id: &str,
    now: DateTime<Utc>,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO extension_timers (extension_id, timer_id, last_run_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT (extension_id, timer_id) DO UPDATE SET last_run_at = excluded.last_run_at",
        params![extension_id, timer_id, time::fmt(now)],
    )?;
    Ok(())
}

/// What started a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    /// A button in the web UI.
    Action,
    Timer,
    /// A video or artist event.
    Hook,
}

impl TriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TriggerKind::Action => "action",
            TriggerKind::Timer => "timer",
            TriggerKind::Hook => "hook",
        }
    }
}

impl FromStr for TriggerKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "action" => Ok(TriggerKind::Action),
            "timer" => Ok(TriggerKind::Timer),
            "hook" => Ok(TriggerKind::Hook),
            _ => Err(format!("unknown trigger {s:?}")),
        }
    }
}

/// Lifecycle of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Queued => "queued",
            RunState::Running => "running",
            RunState::Done => "done",
            RunState::Failed => "failed",
            RunState::Cancelled => "cancelled",
        }
    }

    /// Queued or running.
    pub fn is_active(self) -> bool {
        matches!(self, RunState::Queued | RunState::Running)
    }
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RunState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => RunState::Queued,
            "running" => RunState::Running,
            "done" => RunState::Done,
            "failed" => RunState::Failed,
            "cancelled" => RunState::Cancelled,
            _ => return Err(format!("unknown run state {s:?}")),
        })
    }
}

/// A new run.
#[derive(Debug, Clone)]
pub struct NewRun {
    pub extension_id: String,
    pub trigger: TriggerKind,
    /// Action id, timer id or event type.
    pub name: String,
    pub handler: String,
    pub video_id: Option<VideoId>,
    pub artist_id: Option<ArtistId>,
    /// Action parameters or the event.
    pub payload: Value,
}

/// A queued, running or finished run.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: i64,
    pub extension_id: String,
    pub trigger: TriggerKind,
    pub name: String,
    pub handler: String,
    pub video_id: Option<VideoId>,
    pub artist_id: Option<ArtistId>,
    pub payload: Value,
    pub state: RunState,
    pub attempts: i64,
    pub max_attempts: i64,
    pub message: Option<String>,
    /// JSON array of log lines.
    pub log: Value,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

const RUN_COLUMNS: &str = "id, extension_id, trigger_kind, trigger_name, handler, video_id, \
    artist_id, payload, state, attempts, max_attempts, message, log, created_at, started_at, \
    finished_at";

fn run_from_row(r: &Row<'_>) -> Result<Run, rusqlite::Error> {
    let trigger: String = r.get(2)?;
    let payload: String = r.get(7)?;
    let state: String = r.get(8)?;
    let log: String = r.get(12)?;
    Ok(Run {
        id: r.get(0)?,
        extension_id: r.get(1)?,
        trigger: trigger.parse().map_err(parse_err)?,
        name: r.get(3)?,
        handler: r.get(4)?,
        video_id: r.get::<_, Option<i64>>(5)?.map(VideoId),
        artist_id: r.get::<_, Option<i64>>(6)?.map(ArtistId),
        payload: serde_json::from_str(&payload).map_err(json_err)?,
        state: state.parse().map_err(parse_err)?,
        attempts: r.get(9)?,
        max_attempts: r.get(10)?,
        message: r.get(11)?,
        log: serde_json::from_str(&log).map_err(json_err)?,
        created_at: r.get(13)?,
        started_at: r.get(14)?,
        finished_at: r.get(15)?,
    })
}

/// Queues a run.
pub fn enqueue(conn: &Connection, run: &NewRun) -> Result<i64, DbError> {
    let max_attempts = match run.trigger {
        TriggerKind::Hook => HOOK_ATTEMPTS,
        TriggerKind::Action | TriggerKind::Timer => 1,
    };
    conn.execute(
        "INSERT INTO extension_runs (extension_id, trigger_kind, trigger_name, handler, video_id, \
         artist_id, payload, state, max_attempts, run_after, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'queued', ?8, ?9, ?9)",
        params![
            run.extension_id,
            run.trigger.as_str(),
            run.name,
            run.handler,
            run.video_id.map(|v| v.0),
            run.artist_id.map(|a| a.0),
            serde_json::to_string(&run.payload)?,
            max_attempts,
            time::now(),
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Queues a run for each `(extension id, handler)` that listens to this event. Call it in the
/// transaction that stores the event, so an event is never stored without its hooks.
pub fn enqueue_hooks(
    conn: &Connection,
    event: &Event,
    listeners: &[(String, String)],
) -> Result<(), DbError> {
    for (extension_id, handler) in listeners {
        enqueue(
            conn,
            &NewRun {
                extension_id: extension_id.clone(),
                trigger: TriggerKind::Hook,
                name: event.kind.type_name(),
                handler: handler.clone(),
                video_id: event.video_id,
                artist_id: event.kind.artist_id(),
                payload: serde_json::to_value(event)?,
            },
        )?;
    }
    Ok(())
}

/// Starts the next due run among `extensions`, skipping extensions that already have a
/// running one. Actions go first, so a click does not wait behind a long queue of hooks.
pub fn claim(
    conn: &Connection,
    extensions: &[String],
    now: DateTime<Utc>,
) -> Result<Option<Run>, DbError> {
    let now = time::fmt(now);
    let id: Option<i64> = conn
        .prepare_cached(
            "SELECT id FROM extension_runs r WHERE state = 'queued' AND run_after <= ?1 \
             AND extension_id IN (SELECT value FROM json_each(?2)) \
             AND NOT EXISTS (SELECT 1 FROM extension_runs o \
                             WHERE o.state = 'running' AND o.extension_id = r.extension_id) \
             ORDER BY trigger_kind = 'action' DESC, id LIMIT 1",
        )?
        .query_row(params![now, serde_json::to_string(extensions)?], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(id) = id else { return Ok(None) };
    conn.execute(
        "UPDATE extension_runs SET state = 'running', attempts = attempts + 1, started_at = ?2, \
         message = NULL WHERE id = ?1",
        params![id, now],
    )?;
    Ok(Some(get_run(conn, id)?))
}

pub fn get_run(conn: &Connection, id: i64) -> Result<Run, DbError> {
    conn.query_row(
        &format!("SELECT {RUN_COLUMNS} FROM extension_runs WHERE id = ?1"),
        [id],
        run_from_row,
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("extension run {id}")))
}

/// Runs, newest first; of one extension or of all.
pub fn list_runs(
    conn: &Connection,
    extension_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Run>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {RUN_COLUMNS} FROM extension_runs WHERE ?1 IS NULL OR extension_id = ?1 \
         ORDER BY id DESC LIMIT ?2"
    ))?;
    let rows = stmt.query_map(params![extension_id, limit as i64], run_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A run of this trigger is queued or running.
pub fn has_active_run(
    conn: &Connection,
    extension_id: &str,
    trigger: TriggerKind,
    name: &str,
) -> Result<bool, DbError> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM extension_runs WHERE extension_id = ?1 \
         AND trigger_kind = ?2 AND trigger_name = ?3 AND state IN ('queued', 'running'))",
        params![extension_id, trigger.as_str(), name],
        |r| r.get(0),
    )?)
}

/// Stores the log of a run (also while it is still running).
pub fn set_log(conn: &Connection, id: i64, log: &Value) -> Result<(), DbError> {
    conn.execute(
        "UPDATE extension_runs SET log = ?2 WHERE id = ?1",
        params![id, serde_json::to_string(log)?],
    )?;
    Ok(())
}

/// Ends a running run. A failed run with attempts left is queued again after a backoff.
/// Returns the new state.
pub fn finish(
    conn: &Connection,
    id: i64,
    state: RunState,
    message: Option<&str>,
    now: DateTime<Utc>,
) -> Result<RunState, DbError> {
    let run = get_run(conn, id)?;
    let retry = state == RunState::Failed && run.attempts < run.max_attempts;
    let state = if retry { RunState::Queued } else { state };
    // 1 minute, then 5 minutes.
    let run_after = now + Duration::minutes(if run.attempts <= 1 { 1 } else { 5 });
    conn.execute(
        "UPDATE extension_runs SET state = ?2, message = ?3, \
         finished_at = CASE WHEN ?4 THEN NULL ELSE ?5 END, \
         run_after = CASE WHEN ?4 THEN ?6 ELSE run_after END WHERE id = ?1",
        params![
            id,
            state.as_str(),
            message,
            retry,
            time::fmt(now),
            time::fmt(run_after)
        ],
    )?;
    conn.execute(
        "DELETE FROM extension_runs WHERE extension_id = ?1 AND state IN ('done', 'failed', \
         'cancelled') AND id <= (SELECT id FROM extension_runs WHERE extension_id = ?1 \
         AND state IN ('done', 'failed', 'cancelled') ORDER BY id DESC LIMIT 1 OFFSET ?2)",
        params![run.extension_id, KEEP_RUNS],
    )?;
    Ok(state)
}

/// Cancels a run that has not started. Returns whether it was still queued.
pub fn cancel_queued(conn: &Connection, id: i64) -> Result<bool, DbError> {
    let changed = conn.execute(
        "UPDATE extension_runs SET state = 'cancelled', finished_at = ?2 \
         WHERE id = ?1 AND state = 'queued'",
        params![id, time::now()],
    )?;
    Ok(changed > 0)
}

/// Handles runs that a stopped server left running: hooks with attempts left are queued again,
/// everything else failed. Call it once at startup.
pub fn recover_interrupted(conn: &Connection) -> Result<usize, DbError> {
    let now = time::now();
    let requeued = conn.execute(
        "UPDATE extension_runs SET state = 'queued', run_after = ?1 \
         WHERE state = 'running' AND attempts < max_attempts",
        [&now],
    )?;
    let failed = conn.execute(
        "UPDATE extension_runs SET state = 'failed', finished_at = ?1, \
         message = 'interrupted by a server restart' WHERE state = 'running'",
        [&now],
    )?;
    Ok(requeued + failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use serde_json::json;
    use vp_core::events::EventKind;

    fn run(ext: &str, trigger: TriggerKind) -> NewRun {
        NewRun {
            extension_id: ext.into(),
            trigger,
            name: "x".into(),
            handler: "x".into(),
            video_id: None,
            artist_id: None,
            payload: json!({}),
        }
    }

    #[test]
    fn runs_of_one_extension_do_not_overlap_and_actions_go_first() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let now = Utc::now() + Duration::seconds(1);
            let both = ["a".to_owned(), "b".to_owned()];
            let hook = enqueue(c, &run("a", TriggerKind::Hook))?;
            let action = enqueue(c, &run("a", TriggerKind::Action))?;
            let other = enqueue(c, &run("b", TriggerKind::Timer))?;
            assert!(claim(c, &[], now)?.is_none());
            assert_eq!(claim(c, &both, now)?.unwrap().id, action);
            assert_eq!(claim(c, &both, now)?.unwrap().id, other);
            assert!(claim(c, &both, now)?.is_none());
            finish(c, action, RunState::Done, Some("ok"), now)?;
            assert_eq!(claim(c, &both, now)?.unwrap().id, hook);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn failed_hooks_are_retried_and_actions_are_not() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let ext = ["a".to_owned()];
            let mut now = Utc::now() + Duration::seconds(1);
            let id = enqueue(c, &run("a", TriggerKind::Hook))?;
            for expected in [RunState::Queued, RunState::Queued, RunState::Failed] {
                assert_eq!(claim(c, &ext, now)?.unwrap().id, id);
                assert_eq!(
                    finish(c, id, RunState::Failed, Some("boom"), now)?,
                    expected
                );
                assert!(claim(c, &ext, now)?.is_none(), "waits for the backoff");
                now += Duration::minutes(5);
            }
            enqueue(c, &run("a", TriggerKind::Action))?;
            enqueue(c, &run("b", TriggerKind::Hook))?;
            claim(c, &ext, now)?.unwrap();
            claim(c, &["b".to_owned()], now)?.unwrap();
            assert_eq!(recover_interrupted(c)?, 2);
            let states: Vec<_> = list_runs(c, None, 2)?.iter().map(|r| r.state).collect();
            assert_eq!(states, [RunState::Queued, RunState::Failed]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn switching_off_cancels_queued_hooks_and_forget_removes_everything() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            set_enabled(c, "a", true)?;
            set_config(c, "a", &json!({"url": "x"}))?;
            set_state(c, "a", &json!({"cursor": 5}))?;
            let row = get(c, "a")?;
            assert!(row.enabled);
            assert_eq!(row.state["cursor"], 5);
            let event = Event::new(Some(VideoId(4)), EventKind::VideoUnique);
            enqueue_hooks(c, &event, &[("a".into(), "on_unique".into())])?;
            let r = list_runs(c, Some("a"), 5)?.remove(0);
            assert_eq!(
                (r.video_id, r.name.as_str()),
                (Some(VideoId(4)), "video_unique")
            );
            assert_eq!(r.payload["type"], "video_unique");
            set_enabled(c, "a", false)?;
            assert_eq!(get_run(c, r.id)?.state, RunState::Cancelled);
            forget(c, "a")?;
            assert!(list_runs(c, Some("a"), 5)?.is_empty());
            assert_eq!(get(c, "a")?, ExtensionRow::new("a"));
            Ok(())
        })
        .unwrap();
    }
}
