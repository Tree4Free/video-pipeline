//! Detected duplicates and "not a duplicate" exceptions.

use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use vp_core::VideoId;
use vp_core::events::MatchType;
use vp_core::paths::{Area, LogicalPath};

use crate::videos::{Suggestion, Video};
use crate::{DbError, artists, time};

/// State of a duplicate record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DuplicateStatus {
    /// Waiting for a decision.
    Open,
    /// The new video replaced the existing one.
    Replaced,
    /// The new video was discarded.
    Discarded,
    /// Both videos are kept; the pair is recorded as an exception.
    NotDuplicate,
}

impl DuplicateStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DuplicateStatus::Open => "OPEN",
            DuplicateStatus::Replaced => "REPLACED",
            DuplicateStatus::Discarded => "DISCARDED",
            DuplicateStatus::NotDuplicate => "NOT_DUPLICATE",
        }
    }
}

impl FromStr for DuplicateStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "OPEN" => DuplicateStatus::Open,
            "REPLACED" => DuplicateStatus::Replaced,
            "DISCARDED" => DuplicateStatus::Discarded,
            "NOT_DUPLICATE" => DuplicateStatus::NotDuplicate,
            _ => return Err(format!("unknown duplicate status {s:?}")),
        })
    }
}

/// Text form of a match type in the database.
pub fn match_type_str(t: MatchType) -> &'static str {
    match t {
        MatchType::Exact => "exact",
        MatchType::Perceptual => "perceptual",
        MatchType::Partial => "partial",
    }
}

fn parse_match_type(s: &str) -> Result<MatchType, String> {
    Ok(match s {
        "exact" => MatchType::Exact,
        "perceptual" => MatchType::Perceptual,
        "partial" => MatchType::Partial,
        _ => return Err(format!("unknown match type {s:?}")),
    })
}

/// A new duplicate record.
#[derive(Debug, Clone, PartialEq)]
pub struct NewDuplicate {
    pub video_id: VideoId,
    pub existing_id: VideoId,
    pub match_type: MatchType,
    pub query_match_pct: f64,
    pub target_match_pct: f64,
    /// Thresholds used for the decision, as JSON.
    pub thresholds: serde_json::Value,
}

/// A duplicate row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Duplicate {
    pub id: i64,
    pub video_id: VideoId,
    pub existing_id: VideoId,
    pub match_type: MatchType,
    pub query_match_pct: Option<f64>,
    pub target_match_pct: Option<f64>,
    pub new_is_better: Option<bool>,
    /// The quality comparison as stored by [`set_comparison`].
    pub comparison: Option<serde_json::Value>,
    pub status: DuplicateStatus,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

const COLUMNS: &str = "id, video_id, existing_id, match_type, query_match_pct, target_match_pct, \
    new_is_better, status, created_at, resolved_at, comparison";

fn conv_err(msg: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, msg.into())
}

fn from_row(row: &Row<'_>) -> Result<Duplicate, rusqlite::Error> {
    let match_type: String = row.get(3)?;
    let status: String = row.get(7)?;
    Ok(Duplicate {
        id: row.get(0)?,
        video_id: VideoId(row.get(1)?),
        existing_id: VideoId(row.get(2)?),
        match_type: parse_match_type(&match_type).map_err(conv_err)?,
        query_match_pct: row.get(4)?,
        target_match_pct: row.get(5)?,
        new_is_better: row.get(6)?,
        status: status.parse().map_err(conv_err)?,
        created_at: row.get(8)?,
        resolved_at: row.get(9)?,
        // A broken JSON value only hides the comparison; it never fails the read.
        comparison: row
            .get::<_, Option<String>>(10)?
            .and_then(|s| serde_json::from_str(&s).ok()),
    })
}

/// Records an open duplicate. If an open record for the same pair exists, its id is returned
/// and nothing is inserted (idempotent).
pub fn insert(conn: &Connection, d: &NewDuplicate) -> Result<i64, DbError> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM duplicates WHERE video_id = ?1 AND existing_id = ?2 \
             AND status = 'OPEN'",
            params![d.video_id.0, d.existing_id.0],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO duplicates (video_id, existing_id, match_type, query_match_pct, \
         target_match_pct, thresholds, status, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'OPEN', ?7)",
        params![
            d.video_id.0,
            d.existing_id.0,
            match_type_str(d.match_type),
            d.query_match_pct,
            d.target_match_pct,
            serde_json::to_string(&d.thresholds)?,
            time::now(),
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Duplicate, DbError> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM duplicates WHERE id = ?1"),
        [id],
        from_row,
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("duplicate {id}")))
}

/// Duplicate records of a new video, best match first.
pub fn for_video(conn: &Connection, video_id: VideoId) -> Result<Vec<Duplicate>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM duplicates WHERE video_id = ?1 \
         ORDER BY MAX(COALESCE(query_match_pct, 0), COALESCE(target_match_pct, 0)) DESC, id"
    ))?;
    let rows = stmt.query_map([video_id.0], from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// All open duplicate records, oldest first.
pub fn list_open(conn: &Connection) -> Result<Vec<Duplicate>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM duplicates WHERE status = 'OPEN' ORDER BY id"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// New videos that wait for a decision and are the identical file (same SHA-256 on arrival) of
/// a video filed in the library, each with that library video. Oldest first; a new video with
/// several identical library videos appears once per library video.
pub fn identical_to_library(conn: &Connection) -> Result<Vec<(VideoId, VideoId)>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT d.video_id, d.existing_id FROM duplicates d \
         JOIN videos n ON n.id = d.video_id AND n.status = 'DUPLICATE' \
         JOIN videos e ON e.id = d.existing_id AND e.status IN ('STORED', 'UNORGANIZED') \
         WHERE d.status = 'OPEN' AND d.match_type = 'exact' ORDER BY d.video_id, d.id",
    )?;
    let rows = stmt.query_map([], |r| Ok((VideoId(r.get(0)?), VideoId(r.get(1)?))))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Stores the quality comparison of a duplicate record.
pub fn set_comparison(
    conn: &Connection,
    id: i64,
    new_is_better: bool,
    comparison: &serde_json::Value,
) -> Result<(), DbError> {
    conn.execute(
        "UPDATE duplicates SET new_is_better = ?2, comparison = ?3 WHERE id = ?1",
        params![id, new_is_better, serde_json::to_string(comparison)?],
    )?;
    Ok(())
}

/// Closes all open records of a new video with a decision.
pub fn resolve_for_video(
    conn: &Connection,
    video_id: VideoId,
    status: DuplicateStatus,
) -> Result<usize, DbError> {
    Ok(conn.execute(
        "UPDATE duplicates SET status = ?2, resolved_at = ?3 WHERE video_id = ?1 \
         AND status = 'OPEN'",
        params![video_id.0, status.as_str(), time::now()],
    )?)
}

/// Closes a duplicate record with a decision.
pub fn resolve(conn: &Connection, id: i64, status: DuplicateStatus) -> Result<(), DbError> {
    let changed = conn.execute(
        "UPDATE duplicates SET status = ?2, resolved_at = ?3 WHERE id = ?1",
        params![id, status.as_str(), time::now()],
    )?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("duplicate {id}")));
    }
    Ok(())
}

/// The names of a video that a new one replaces, recorded before its file goes to the trash.
/// The decision stores it under `replaces` in the payload of the sort job, so the new video
/// takes over the file name of the original.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplacedNames {
    pub original_name: String,
    #[serde(default)]
    pub inbox_relpath: Option<String>,
    /// Where the video was filed; `None` if it was not in the library yet.
    #[serde(default)]
    pub library: Option<LibraryNames>,
}

/// Path and naming of a library video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryNames {
    pub path: LogicalPath,
    pub artist: Option<String>,
    pub title: Option<String>,
    pub rule: Option<String>,
    pub suggestion: Option<Suggestion>,
}

impl ReplacedNames {
    /// The current names of `video`.
    pub fn of(conn: &Connection, video: &Video) -> Result<Self, DbError> {
        let library = match video.path.clone() {
            Some(path) if path.area() == Some(Area::Library) => Some(LibraryNames {
                path,
                artist: match video.artist_id {
                    Some(id) => Some(artists::get(conn, id)?.name),
                    None => None,
                },
                title: video.title.clone(),
                rule: video.sort_rule.clone(),
                suggestion: video.suggestion.clone(),
            }),
            _ => None,
        };
        Ok(Self {
            original_name: video.original_name.clone(),
            inbox_relpath: video.inbox_relpath.clone(),
            library,
        })
    }
}

fn ordered(a: VideoId, b: VideoId) -> (i64, i64) {
    if a.0 <= b.0 { (a.0, b.0) } else { (b.0, a.0) }
}

/// Records that two videos are not duplicates of each other. Idempotent.
pub fn add_exception(conn: &Connection, a: VideoId, b: VideoId) -> Result<(), DbError> {
    let (a, b) = ordered(a, b);
    conn.execute(
        "INSERT OR IGNORE INTO duplicate_exceptions (video_a, video_b, created_at) \
         VALUES (?1, ?2, ?3)",
        params![a, b, time::now()],
    )?;
    Ok(())
}

/// Removes an exception. Idempotent.
pub fn remove_exception(conn: &Connection, a: VideoId, b: VideoId) -> Result<(), DbError> {
    let (a, b) = ordered(a, b);
    conn.execute(
        "DELETE FROM duplicate_exceptions WHERE video_a = ?1 AND video_b = ?2",
        params![a, b],
    )?;
    Ok(())
}

/// All exception pairs, each with the smaller id first.
pub fn exceptions(conn: &Connection) -> Result<Vec<(VideoId, VideoId)>, DbError> {
    let mut stmt =
        conn.prepare_cached("SELECT video_a, video_b FROM duplicate_exceptions ORDER BY 1, 2")?;
    let rows = stmt.query_map([], |r| Ok((VideoId(r.get(0)?), VideoId(r.get(1)?))))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;
    use crate::videos::{self, NewVideo, Origin};

    fn video(c: &Connection, name: &str) -> VideoId {
        videos::insert(
            c,
            &NewVideo {
                origin: Origin::Inbox,
                original_name: name.into(),
                inbox_relpath: None,
                path: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn insert_is_idempotent_and_resolves() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let a = video(c, "a.mp4");
            let b = video(c, "b.mp4");
            let new = NewDuplicate {
                video_id: b,
                existing_id: a,
                match_type: MatchType::Perceptual,
                query_match_pct: 95.0,
                target_match_pct: 90.0,
                thresholds: serde_json::json!({"distance_tolerance": 31}),
            };
            let id = insert(c, &new)?;
            assert_eq!(insert(c, &new)?, id);
            let rows = for_video(c, b)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].match_type, MatchType::Perceptual);
            assert_eq!(list_open(c)?.len(), 1);
            resolve(c, id, DuplicateStatus::NotDuplicate)?;
            assert!(list_open(c)?.is_empty());
            assert_eq!(get(c, id)?.status, DuplicateStatus::NotDuplicate);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn exceptions_are_unordered_pairs() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let a = video(c, "a.mp4");
            let b = video(c, "b.mp4");
            add_exception(c, b, a)?;
            add_exception(c, a, b)?;
            assert_eq!(exceptions(c)?, vec![(a, b)]);
            remove_exception(c, b, a)?;
            assert!(exceptions(c)?.is_empty());
            Ok(())
        })
        .unwrap();
    }
}
