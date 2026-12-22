//! Event log: the per-video timeline shown in the UI.

use rusqlite::{Connection, params};
use vp_core::VideoId;
use vp_core::events::Event;

use crate::{DbError, time};

/// Appends an event. Transient events are skipped. Appending the same id twice is a no-op.
/// Returns whether the event was added.
pub fn append(conn: &Connection, event: &Event) -> Result<bool, DbError> {
    if event.kind.is_transient() {
        return Ok(false);
    }
    let added = conn.execute(
        "INSERT OR IGNORE INTO events (id, video_id, type, time, data) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            event.id,
            event.video_id.map(|v| v.0),
            event.kind.type_name(),
            time::fmt(event.time),
            serde_json::to_string(event)?,
        ],
    )?;
    Ok(added > 0)
}

/// Events of a video in order.
pub fn for_video(conn: &Connection, video_id: VideoId) -> Result<Vec<Event>, DbError> {
    let mut stmt =
        conn.prepare_cached("SELECT data FROM events WHERE video_id = ?1 ORDER BY id")?;
    let rows = stmt.query_map([video_id.0], |r| r.get::<_, String>(0))?;
    rows.map(|data| Ok(serde_json::from_str(&data?)?)).collect()
}

/// The newest events across all videos, newest first.
pub fn recent(conn: &Connection, limit: usize) -> Result<Vec<Event>, DbError> {
    let mut stmt = conn.prepare_cached("SELECT data FROM events ORDER BY id DESC LIMIT ?1")?;
    let rows = stmt.query_map([limit as i64], |r| r.get::<_, String>(0))?;
    rows.map(|data| Ok(serde_json::from_str(&data?)?)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use vp_core::events::EventKind;

    #[test]
    fn append_and_read_timeline() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let a = Event::new(Some(VideoId(1)), EventKind::HashQueued);
            let b = Event::new(Some(VideoId(1)), EventKind::VideoUnique);
            let p = Event::new(
                Some(VideoId(1)),
                EventKind::HashProgress {
                    worker: "w".into(),
                    percent: 5.0,
                },
            );
            assert!(append(c, &a)?);
            assert!(!append(c, &a)?);
            append(c, &p)?;
            append(c, &b)?;
            append(c, &Event::new(Some(VideoId(2)), EventKind::HashQueued))?;
            let timeline = for_video(c, VideoId(1))?;
            assert_eq!(timeline, vec![a.clone(), b.clone()]);
            assert_eq!(recent(c, 2)?.len(), 2);
            Ok(())
        })
        .unwrap();
    }
}
