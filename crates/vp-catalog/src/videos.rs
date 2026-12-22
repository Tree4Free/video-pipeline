//! Videos.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use vp_core::VideoId;
use vp_core::ids::ArtistId;
use vp_core::paths::LogicalPath;
use vp_core::probe::ProbeInfo;

use crate::{DbError, time};

/// Where a video is in the pipeline.
///
/// ```text
/// inbox:  INGESTED → PROBED → HASHED ─┬─→ STORED | UNORGANIZED
///                                     └─→ DUPLICATE ─→ (accept / not a duplicate) → STORED | UNORGANIZED
///                                                    └→ (discard) → DISCARDED
/// import: IMPORTED → PROBED → HASHED → STORED | UNORGANIZED
/// every step before storing ──error──→ REJECTED;   STORED → REPLACED
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VideoStatus {
    Ingested,
    Imported,
    Probed,
    Hashed,
    Duplicate,
    Stored,
    Unorganized,
    Rejected,
    Replaced,
    Discarded,
}

impl VideoStatus {
    pub const ALL: [VideoStatus; 10] = [
        VideoStatus::Ingested,
        VideoStatus::Imported,
        VideoStatus::Probed,
        VideoStatus::Hashed,
        VideoStatus::Duplicate,
        VideoStatus::Stored,
        VideoStatus::Unorganized,
        VideoStatus::Rejected,
        VideoStatus::Replaced,
        VideoStatus::Discarded,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            VideoStatus::Ingested => "INGESTED",
            VideoStatus::Imported => "IMPORTED",
            VideoStatus::Probed => "PROBED",
            VideoStatus::Hashed => "HASHED",
            VideoStatus::Duplicate => "DUPLICATE",
            VideoStatus::Stored => "STORED",
            VideoStatus::Unorganized => "UNORGANIZED",
            VideoStatus::Rejected => "REJECTED",
            VideoStatus::Replaced => "REPLACED",
            VideoStatus::Discarded => "DISCARDED",
        }
    }

    /// The video is part of the library (its hashes belong in the matcher index).
    pub fn in_library(self) -> bool {
        matches!(self, VideoStatus::Stored | VideoStatus::Unorganized)
    }
}

impl fmt::Display for VideoStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for VideoStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        VideoStatus::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| format!("unknown video status {s:?}"))
    }
}

/// How a video entered the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Dropped into the inbox.
    Inbox,
    /// Imported from an existing library folder (migration).
    Import,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Inbox => "inbox",
            Origin::Import => "import",
        }
    }
}

impl FromStr for Origin {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "inbox" => Ok(Origin::Inbox),
            "import" => Ok(Origin::Import),
            _ => Err(format!("unknown origin {s:?}")),
        }
    }
}

/// Parameters of a new video.
#[derive(Debug, Clone)]
pub struct NewVideo {
    pub origin: Origin,
    pub original_name: String,
    pub inbox_relpath: Option<String>,
    pub path: Option<LogicalPath>,
}

/// A video row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Video {
    pub id: VideoId,
    pub status: VideoStatus,
    pub origin: Origin,
    pub original_name: String,
    pub inbox_relpath: Option<String>,
    pub path: Option<LogicalPath>,
    pub sha256: Option<String>,
    pub size_bytes: Option<i64>,
    pub probe: Option<ProbeInfo>,
    pub hash_profile: Option<String>,
    pub frame_count: Option<i64>,
    /// When the match job checked the video against the library.
    pub matched_at: Option<String>,
    pub artist_id: Option<ArtistId>,
    pub title: Option<String>,
    pub sort_rule: Option<String>,
    pub suggested_artist_id: Option<ArtistId>,
    pub replaced_by: Option<VideoId>,
    pub created_at: String,
    pub updated_at: String,
    /// What the name of an unsorted video suggests, when that artist is not in the list.
    pub suggestion: Option<Suggestion>,
}

/// An artist that is not in the artist list, with the title, as read from a file name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub artist: String,
    pub title: String,
}

const COLUMNS: &str = "id, status, origin, original_name, inbox_relpath, path, sha256, size_bytes, \
    probe, hash_profile, frame_count, artist_id, title, sort_rule, suggested_artist_id, \
    replaced_by, created_at, updated_at, matched_at, suggested_artist, suggested_title";

fn conv_err(msg: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, msg.into())
}

fn from_row(row: &Row<'_>) -> Result<Video, rusqlite::Error> {
    let status: String = row.get(1)?;
    let origin: String = row.get(2)?;
    let path: Option<String> = row.get(5)?;
    let probe: Option<String> = row.get(8)?;
    Ok(Video {
        id: VideoId(row.get(0)?),
        status: status.parse().map_err(conv_err)?,
        origin: origin.parse().map_err(conv_err)?,
        original_name: row.get(3)?,
        inbox_relpath: row.get(4)?,
        path: path
            .map(LogicalPath::new)
            .transpose()
            .map_err(|e| conv_err(e.to_string()))?,
        sha256: row.get(6)?,
        size_bytes: row.get(7)?,
        probe: probe
            .map(|p| serde_json::from_str(&p))
            .transpose()
            .map_err(|e| conv_err(e.to_string()))?,
        hash_profile: row.get(9)?,
        frame_count: row.get(10)?,
        artist_id: row.get::<_, Option<i64>>(11)?.map(ArtistId),
        title: row.get(12)?,
        sort_rule: row.get(13)?,
        suggested_artist_id: row.get::<_, Option<i64>>(14)?.map(ArtistId),
        replaced_by: row.get::<_, Option<i64>>(15)?.map(VideoId),
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        matched_at: row.get(18)?,
        suggestion: row
            .get::<_, Option<String>>(19)?
            .zip(row.get::<_, Option<String>>(20)?)
            .map(|(artist, title)| Suggestion { artist, title }),
    })
}

/// Inserts a video with status `INGESTED` (inbox) or `IMPORTED` (import).
pub fn insert(conn: &Connection, v: &NewVideo) -> Result<VideoId, DbError> {
    let status = match v.origin {
        Origin::Inbox => VideoStatus::Ingested,
        Origin::Import => VideoStatus::Imported,
    };
    let now = time::now();
    conn.execute(
        "INSERT INTO videos (status, origin, original_name, inbox_relpath, path, created_at, \
         updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![
            status.as_str(),
            v.origin.as_str(),
            v.original_name,
            v.inbox_relpath,
            v.path.as_ref().map(LogicalPath::as_str),
            now,
        ],
    )?;
    Ok(VideoId(conn.last_insert_rowid()))
}

pub fn get(conn: &Connection, id: VideoId) -> Result<Video, DbError> {
    find(conn, id)?.ok_or_else(|| DbError::NotFound(format!("video {id}")))
}

pub fn find(conn: &Connection, id: VideoId) -> Result<Option<Video>, DbError> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM videos WHERE id = ?1"),
            [id.0],
            from_row,
        )
        .optional()?)
}

/// Video currently at `path`.
pub fn find_by_path(conn: &Connection, path: &LogicalPath) -> Result<Option<Video>, DbError> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM videos WHERE path = ?1"),
            [path.as_str()],
            from_row,
        )
        .optional()?)
}

/// Videos with this SHA-256, excluding `except`.
pub fn find_by_sha256(
    conn: &Connection,
    sha256: &str,
    except: VideoId,
) -> Result<Vec<Video>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM videos WHERE sha256 = ?1 AND id != ?2 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![sha256, except.0], from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn set_status(conn: &Connection, id: VideoId, status: VideoStatus) -> Result<(), DbError> {
    update(
        conn,
        id,
        "status = ?2",
        params![id.0, status.as_str(), time::now()],
    )
}

/// Records that the match job has checked the video.
pub fn set_matched(conn: &Connection, id: VideoId) -> Result<(), DbError> {
    let now = time::now();
    let changed = conn.execute(
        "UPDATE videos SET matched_at = ?2, updated_at = ?2 WHERE id = ?1",
        params![id.0, now],
    )?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("video {id}")));
    }
    Ok(())
}

pub fn set_path(conn: &Connection, id: VideoId, path: Option<&LogicalPath>) -> Result<(), DbError> {
    update(
        conn,
        id,
        "path = ?2",
        params![id.0, path.map(LogicalPath::as_str), time::now()],
    )
}

/// Stores the probe result and the content hash; sets status `PROBED`.
pub fn set_probe(
    conn: &Connection,
    id: VideoId,
    probe: &ProbeInfo,
    sha256: &str,
) -> Result<(), DbError> {
    update(
        conn,
        id,
        "status = 'PROBED', probe = ?2, sha256 = ?3, size_bytes = ?4, duration_s = ?5, \
         width = ?6, height = ?7, video_codec = ?8",
        params![
            id.0,
            serde_json::to_string(probe)?,
            sha256,
            probe.size_bytes as i64,
            probe.duration_s,
            probe.width,
            probe.height,
            probe.video_codec,
            time::now(),
        ],
    )
}

/// Records where and under which name the video was filed. Clears an artist suggestion.
pub fn set_sorted(
    conn: &Connection,
    id: VideoId,
    status: VideoStatus,
    path: &LogicalPath,
    artist_id: Option<ArtistId>,
    title: &str,
    rule: &str,
) -> Result<(), DbError> {
    update(
        conn,
        id,
        "status = ?2, path = ?3, artist_id = ?4, title = ?5, sort_rule = ?6, \
         suggested_artist_id = NULL, suggested_artist = NULL, suggested_title = NULL",
        params![
            id.0,
            status.as_str(),
            path.as_str(),
            artist_id.map(|a| a.0),
            title,
            rule,
            time::now(),
        ],
    )
}

/// Sets or clears the artist suggestion of a video.
pub fn set_suggestion(
    conn: &Connection,
    id: VideoId,
    suggestion: Option<&Suggestion>,
) -> Result<(), DbError> {
    update(
        conn,
        id,
        "suggested_artist = ?2, suggested_title = ?3",
        params![
            id.0,
            suggestion.map(|s| &s.artist),
            suggestion.map(|s| &s.title),
            time::now()
        ],
    )
}

/// Unsorted videos with an artist suggestion, oldest first.
pub fn with_suggestion(conn: &Connection) -> Result<Vec<Video>, DbError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM videos \
         WHERE status = 'UNORGANIZED' AND suggested_artist IS NOT NULL ORDER BY id"
    ))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Sets artist, title and naming rule without changing status or path (used by the library
/// import, which reads them from the folder structure).
pub fn set_naming(
    conn: &Connection,
    id: VideoId,
    artist_id: Option<ArtistId>,
    title: &str,
    rule: &str,
) -> Result<(), DbError> {
    update(
        conn,
        id,
        "artist_id = ?2, title = ?3, sort_rule = ?4",
        params![id.0, artist_id.map(|a| a.0), title, rule, time::now()],
    )
}

/// Runs an `UPDATE videos SET <set>, updated_at = ?last WHERE id = ?1`.
///
/// `params` starts with the id and ends with the timestamp.
fn update(
    conn: &Connection,
    id: VideoId,
    set: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<(), DbError> {
    let ts_idx = params.len();
    let sql = format!("UPDATE videos SET {set}, updated_at = ?{ts_idx} WHERE id = ?1");
    let changed = conn.execute(&sql, params)?;
    if changed == 0 {
        return Err(DbError::NotFound(format!("video {id}")));
    }
    Ok(())
}

/// Number of videos per status.
pub fn count_by_status(conn: &Connection) -> Result<Vec<(VideoStatus, i64)>, DbError> {
    let mut stmt =
        conn.prepare_cached("SELECT status, COUNT(*) FROM videos GROUP BY status ORDER BY status")?;
    let rows = stmt.query_map([], |r| {
        let s: String = r.get(0)?;
        Ok((s.parse().map_err(conv_err)?, r.get(1)?))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Filter for [`list`].
#[derive(Debug, Clone, Default)]
pub struct VideoFilter {
    pub status: Option<VideoStatus>,
    pub artist_id: Option<ArtistId>,
    /// Case-insensitive substring of the original name, the title or the path.
    pub search: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

/// Videos, newest first.
pub fn list(conn: &Connection, filter: &VideoFilter) -> Result<Vec<Video>, DbError> {
    // Only the conditions that apply are part of the query: with `?1 IS NULL OR status = ?1`
    // SQLite cannot use the status index and scans the whole table.
    let mut conditions = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(status) = filter.status {
        values.push(status.as_str().to_owned().into());
        conditions.push(format!("status = ?{}", values.len()));
    }
    if let Some(artist) = filter.artist_id {
        values.push(artist.0.into());
        conditions.push(format!("artist_id = ?{}", values.len()));
    }
    if let Some(search) = &filter.search {
        values.push(format!("%{}%", search.trim()).into());
        let n = values.len();
        conditions.push(format!(
            "(original_name LIKE ?{n} OR title LIKE ?{n} OR path LIKE ?{n})"
        ));
    }
    let limit = if filter.limit == 0 { 100 } else { filter.limit };
    values.push((limit as i64).into());
    values.push((filter.offset as i64).into());
    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {} ", conditions.join(" AND "))
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM videos {where_clause}ORDER BY id DESC LIMIT ?{} OFFSET ?{}",
        values.len() - 1,
        values.len()
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values), from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    fn probe() -> ProbeInfo {
        serde_json::from_value(serde_json::json!({
            "container": "mov,mp4", "video_codec": "h264", "width": 1920, "height": 1080,
            "hdr": "sdr", "duration_s": 12.5, "size_bytes": 1000,
            "audio_streams": [], "subtitle_streams": []
        }))
        .unwrap()
    }

    #[test]
    fn insert_probe_sort_and_list() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let id = insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "Lena Muster - Sommerlied.mp4".into(),
                    inbox_relpath: Some("Lena Muster - Sommerlied.mp4".into()),
                    path: Some(LogicalPath::new("work/1/Lena Muster - Sommerlied.mp4").unwrap()),
                },
            )?;
            let v = get(c, id)?;
            assert_eq!(v.status, VideoStatus::Ingested);

            set_probe(c, id, &probe(), "ab12")?;
            let v = get(c, id)?;
            assert_eq!(v.status, VideoStatus::Probed);
            assert_eq!(v.probe.unwrap().width, 1920);
            assert_eq!(v.sha256.as_deref(), Some("ab12"));

            let path = LogicalPath::new("library/jkl/Lena Muster/Sommerlied.mp4").unwrap();
            set_sorted(
                c,
                id,
                VideoStatus::Stored,
                &path,
                None,
                "Sommerlied",
                "separator",
            )?;
            assert_eq!(find_by_path(c, &path)?.unwrap().id, id);
            assert_eq!(get(c, id)?.title.as_deref(), Some("Sommerlied"));

            let other = insert(
                c,
                &NewVideo {
                    origin: Origin::Import,
                    original_name: "x.mkv".into(),
                    inbox_relpath: None,
                    path: None,
                },
            )?;
            assert_eq!(get(c, other)?.status, VideoStatus::Imported);
            set_probe(c, other, &probe(), "ab12")?;
            assert_eq!(find_by_sha256(c, "ab12", id)?.len(), 1);

            let found = list(
                c,
                &VideoFilter {
                    search: Some("sommer".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(found.len(), 1);
            let stored = list(
                c,
                &VideoFilter {
                    status: Some(VideoStatus::Stored),
                    ..Default::default()
                },
            )?;
            assert_eq!(stored.len(), 1);
            let both = |status| {
                list(
                    c,
                    &VideoFilter {
                        status: Some(status),
                        search: Some("sommer".into()),
                        ..Default::default()
                    },
                )
                .map(|v| v.len())
            };
            assert_eq!(both(VideoStatus::Stored)?, stored.len());
            assert_eq!(both(VideoStatus::Unorganized)?, 0);
            // The status filter uses its index instead of scanning the table.
            let plan: String = c.query_row(
                &format!(
                    "EXPLAIN QUERY PLAN SELECT {COLUMNS} FROM videos WHERE status = ?1 \
                     ORDER BY id DESC LIMIT ?2 OFFSET ?3"
                ),
                params!["STORED", 10, 0],
                |r| r.get(3),
            )?;
            assert!(plan.contains("idx_videos_status"), "{plan}");
            assert!(count_by_status(c)?.contains(&(VideoStatus::Probed, 1)));
            assert!(matches!(
                set_status(c, VideoId(999), VideoStatus::Stored),
                Err(DbError::NotFound(_))
            ));
            Ok(())
        })
        .unwrap();
    }
}
