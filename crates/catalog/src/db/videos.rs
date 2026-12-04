//! Tabelle `videos` (Design-Doc 8.2) und Status nach der Zustandsmaschine (Abschnitt 10).

use std::fmt;
use std::str::FromStr;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, Value, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};

use super::query::{Where, fetch_page};
pub use super::stalled::{
    SharedStuckPolicy, StalledVideo, StuckPolicy, count_stalled, is_stalled, stalled,
};
use super::{DbError, Page, PageRequest, Result, SortDirection};

/// Status eines Videos (Design-Doc 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoStatus {
    Discovered,
    Ingested,
    Probed,
    HashQueued,
    Hashed,
    Duplicate,
    /// v0.7: waiting for the sorter to store the file.
    SortQueued,
    EncodeQueued,
    Encoding,
    Verified,
    Stored,
    Unorganized,
    Discarded,
    Rejected,
    Replaced,
}

impl VideoStatus {
    pub const ALL: [VideoStatus; 15] = [
        Self::Discovered,
        Self::Ingested,
        Self::Probed,
        Self::HashQueued,
        Self::Hashed,
        Self::Duplicate,
        Self::SortQueued,
        Self::EncodeQueued,
        Self::Encoding,
        Self::Verified,
        Self::Stored,
        Self::Unorganized,
        Self::Discarded,
        Self::Rejected,
        Self::Replaced,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discovered => "DISCOVERED",
            Self::Ingested => "INGESTED",
            Self::Probed => "PROBED",
            Self::HashQueued => "HASH_QUEUED",
            Self::Hashed => "HASHED",
            Self::Duplicate => "DUPLICATE",
            Self::SortQueued => "SORT_QUEUED",
            Self::EncodeQueued => "ENCODE_QUEUED",
            Self::Encoding => "ENCODING",
            Self::Verified => "VERIFIED",
            Self::Stored => "STORED",
            Self::Unorganized => "UNORGANIZED",
            Self::Discarded => "DISCARDED",
            Self::Rejected => "REJECTED",
            Self::Replaced => "REPLACED",
        }
    }
}

impl fmt::Display for VideoStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for VideoStatus {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| DbError::InvalidValue {
                column: "videos.status",
                value: s.to_owned(),
            })
    }
}

impl ToSql for VideoStatus {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for VideoStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value
            .as_str()?
            .parse()
            .map_err(|e: DbError| FromSqlError::Other(Box::new(e)))
    }
}

/// `videos.encode_status`: second state machine for the optional encoding (Design-Doc 6.8, 10).
///
/// `NotEncoded` is serialized as `NONE` (schema `defs/encode-status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EncodeStatus {
    #[default]
    NotEncoded,
    Queued,
    Encoding,
    Done,
    Skipped,
    Failed,
    Excluded,
}

impl EncodeStatus {
    pub const ALL: [EncodeStatus; 7] = [
        Self::NotEncoded,
        Self::Queued,
        Self::Encoding,
        Self::Done,
        Self::Skipped,
        Self::Failed,
        Self::Excluded,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotEncoded => "NONE",
            Self::Queued => "QUEUED",
            Self::Encoding => "ENCODING",
            Self::Done => "DONE",
            Self::Skipped => "SKIPPED",
            Self::Failed => "FAILED",
            Self::Excluded => "EXCLUDED",
        }
    }
}

impl fmt::Display for EncodeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EncodeStatus {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| DbError::InvalidValue {
                column: "videos.encode_status",
                value: s.to_owned(),
            })
    }
}

impl ToSql for EncodeStatus {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for EncodeStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value
            .as_str()?
            .parse()
            .map_err(|e: DbError| FromSqlError::Other(Box::new(e)))
    }
}

/// Technische Eigenschaften einer Datei (Quelle `src_*` bzw. Ergebnis).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaInfo {
    pub container: Option<String>,
    pub video_codec: Option<String>,
    /// JSON-Array oder kommagetrennt, wie vom Erzeuger-Event geliefert.
    pub audio_codecs: Option<String>,
    pub size_bytes: Option<i64>,
    pub bitrate: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub bit_depth: Option<i64>,
    /// Channels of the best audio stream (`src_audio_channels`; source only, `None` for results).
    pub audio_channels: Option<i64>,
    /// Bit rate of the best audio stream in bit/s (source only).
    pub audio_bitrate: Option<i64>,
    /// Video bit rate in bit/s: total minus known audio bit rates (source only).
    pub video_bitrate: Option<i64>,
}

/// Ergebnis eines Encodes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EncodeInfo {
    pub encode_profile: Option<String>,
    /// JSON inkl. Encoder-Version und Host.
    pub encode_settings: Option<String>,
    pub encoded_on: Option<String>,
    pub encode_seconds: Option<f64>,
}

/// Eine vollständige Zeile aus `videos`.
#[derive(Debug, Clone, PartialEq)]
pub struct Video {
    pub id: i64,
    pub correlation_id: String,
    pub original_name: String,
    pub origin: String,
    pub origin_ref: Option<String>,
    pub status: VideoStatus,
    /// ID of the event/command that last changed `status` (`None` for rows predating migration 5).
    pub status_event_id: Option<String>,
    /// Optional encoding (second state machine, v0.7).
    pub encode_status: EncodeStatus,
    /// ID of the event/command that last changed `encode_status`.
    pub encode_status_event_id: Option<String>,
    /// Reason for `SKIPPED`/`FAILED`.
    pub encode_detail: Option<String>,
    pub stored_path: Option<String>,
    pub replaced_by: Option<i64>,
    pub sha256_original: String,
    pub sha256_stored: Option<String>,
    pub source: MediaInfo,
    pub src_hdr: Option<String>,
    pub result: MediaInfo,
    pub duration_s: Option<f64>,
    pub encode: EncodeInfo,
    pub warnings: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Daten zum Anlegen eines Videos (bei `video.ingested`).
#[derive(Debug, Clone, PartialEq)]
pub struct NewVideo {
    pub correlation_id: String,
    pub original_name: String,
    /// `manual` | `download`
    pub origin: String,
    pub origin_ref: Option<String>,
    pub status: VideoStatus,
    pub sha256_original: String,
    /// Zeitpunkt für `created_at` und `updated_at`.
    pub created_at: String,
}

pub(crate) const COLUMNS: &str = "id, correlation_id, original_name, origin, origin_ref, status, status_event_id, \
    encode_status, encode_status_event_id, encode_detail, stored_path, \
    replaced_by, sha256_original, sha256_stored, \
    src_container, src_video_codec, src_audio_codecs, src_size_bytes, src_bitrate, \
    src_width, src_height, src_fps, src_bit_depth, src_hdr, \
    src_audio_channels, src_audio_bitrate, src_video_bitrate, \
    container, video_codec, audio_codecs, size_bytes, bitrate, width, height, fps, bit_depth, \
    duration_s, encode_profile, encode_settings, encoded_on, encode_seconds, warnings, \
    created_at, updated_at";

pub(crate) fn map_row(r: &Row<'_>) -> rusqlite::Result<Video> {
    Ok(Video {
        id: r.get("id")?,
        correlation_id: r.get("correlation_id")?,
        original_name: r.get("original_name")?,
        origin: r.get("origin")?,
        origin_ref: r.get("origin_ref")?,
        status: r.get("status")?,
        status_event_id: r.get("status_event_id")?,
        encode_status: r.get("encode_status")?,
        encode_status_event_id: r.get("encode_status_event_id")?,
        encode_detail: r.get("encode_detail")?,
        stored_path: r.get("stored_path")?,
        replaced_by: r.get("replaced_by")?,
        sha256_original: r.get("sha256_original")?,
        sha256_stored: r.get("sha256_stored")?,
        source: MediaInfo {
            container: r.get("src_container")?,
            video_codec: r.get("src_video_codec")?,
            audio_codecs: r.get("src_audio_codecs")?,
            size_bytes: r.get("src_size_bytes")?,
            bitrate: r.get("src_bitrate")?,
            width: r.get("src_width")?,
            height: r.get("src_height")?,
            fps: r.get("src_fps")?,
            bit_depth: r.get("src_bit_depth")?,
            audio_channels: r.get("src_audio_channels")?,
            audio_bitrate: r.get("src_audio_bitrate")?,
            video_bitrate: r.get("src_video_bitrate")?,
        },
        src_hdr: r.get("src_hdr")?,
        result: MediaInfo {
            container: r.get("container")?,
            video_codec: r.get("video_codec")?,
            audio_codecs: r.get("audio_codecs")?,
            size_bytes: r.get("size_bytes")?,
            bitrate: r.get("bitrate")?,
            width: r.get("width")?,
            height: r.get("height")?,
            fps: r.get("fps")?,
            bit_depth: r.get("bit_depth")?,
            audio_channels: None,
            audio_bitrate: None,
            video_bitrate: None,
        },
        duration_s: r.get("duration_s")?,
        encode: EncodeInfo {
            encode_profile: r.get("encode_profile")?,
            encode_settings: r.get("encode_settings")?,
            encoded_on: r.get("encoded_on")?,
            encode_seconds: r.get("encode_seconds")?,
        },
        warnings: r.get("warnings")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

/// Legt ein Video an. Idempotent über `correlation_id`: existiert es schon, wird nichts
/// geändert und die vorhandene ID geliefert.
pub fn insert(conn: &Connection, v: &NewVideo) -> Result<i64> {
    conn.execute(
        "INSERT INTO videos (correlation_id, original_name, origin, origin_ref, status,
                             sha256_original, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
         ON CONFLICT(correlation_id) DO NOTHING",
        params![
            v.correlation_id,
            v.original_name,
            v.origin,
            v.origin_ref,
            v.status,
            v.sha256_original,
            v.created_at
        ],
    )?;
    Ok(conn.query_row(
        "SELECT id FROM videos WHERE correlation_id = ?1",
        [&v.correlation_id],
        |r| r.get(0),
    )?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Video>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM videos WHERE id = ?1"),
            [id],
            map_row,
        )
        .optional()?)
}

pub fn get_by_correlation(conn: &Connection, correlation_id: &str) -> Result<Option<Video>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM videos WHERE correlation_id = ?1"),
            [correlation_id],
            map_row,
        )
        .optional()?)
}

pub fn get_by_stored_path(conn: &Connection, stored_path: &str) -> Result<Option<Video>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM videos WHERE stored_path = ?1"),
            [stored_path],
            map_row,
        )
        .optional()?)
}

/// Direct children `(id, stored_path)` of the logical directory `dir` (no trailing slash),
/// via a range scan on the UNIQUE `stored_path` index (`'0'` is the character after `'/'`).
pub fn stored_paths_in_dir(conn: &Connection, dir: &str) -> Result<Vec<(i64, String)>> {
    let lo = format!("{dir}/");
    let hi = format!("{dir}0");
    let mut stmt = conn.prepare(
        "SELECT id, stored_path FROM videos WHERE stored_path >= ?1 AND stored_path < ?2",
    )?;
    let rows = stmt.query_map([&lo, &hi], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, path) = row?;
        if !path[lo.len()..].contains('/') {
            out.push((id, path));
        }
    }
    Ok(out)
}

/// Alle Videos mit derselben SHA-256 des Originals (exakte Duplikate).
pub fn find_by_sha256_original(conn: &Connection, sha256: &str) -> Result<Vec<Video>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM videos WHERE sha256_original = ?1 ORDER BY id"
    ))?;
    let rows = stmt
        .query_map([sha256], map_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn expect_one(n: usize) -> Result<bool> {
    Ok(n == 1)
}

/// Setzt den Status und die ID des auslösenden Events (`None` setzt die Spalte auf NULL).
/// Liefert `false`, wenn es das Video nicht gibt.
pub fn set_status(
    conn: &Connection,
    id: i64,
    status: VideoStatus,
    at: &str,
    event_id: Option<&str>,
) -> Result<bool> {
    expect_one(conn.execute(
        "UPDATE videos SET status = ?2, updated_at = ?3, status_event_id = ?4 WHERE id = ?1",
        params![id, status, at, event_id],
    )?)
}

/// Sets `encode_status` with its reason and the ID of the causing event/command.
/// Returns `false` if the video does not exist.
pub fn set_encode_status(
    conn: &Connection,
    id: i64,
    status: EncodeStatus,
    detail: Option<&str>,
    at: &str,
    event_id: Option<&str>,
) -> Result<bool> {
    expect_one(conn.execute(
        "UPDATE videos SET encode_status = ?2, encode_detail = ?3, updated_at = ?4,
                           encode_status_event_id = ?5 WHERE id = ?1",
        params![id, status, detail, at, event_id],
    )?)
}

/// Schreibt die Probe-Ergebnisse der Quelle (`src_*`, `duration_s`).
pub fn set_source_info(
    conn: &Connection,
    id: i64,
    src: &MediaInfo,
    src_hdr: Option<&str>,
    duration_s: Option<f64>,
    at: &str,
) -> Result<bool> {
    expect_one(conn.execute(
        "UPDATE videos SET
            src_container = :container, src_video_codec = :video_codec,
            src_audio_codecs = :audio_codecs, src_size_bytes = :size_bytes,
            src_bitrate = :bitrate, src_width = :width, src_height = :height,
            src_fps = :fps, src_bit_depth = :bit_depth, src_hdr = :hdr,
            src_audio_channels = :audio_channels, src_audio_bitrate = :audio_bitrate,
            src_video_bitrate = :video_bitrate,
            duration_s = :duration_s, updated_at = :at
         WHERE id = :id",
        named_params! {
            ":id": id,
            ":container": src.container,
            ":video_codec": src.video_codec,
            ":audio_codecs": src.audio_codecs,
            ":size_bytes": src.size_bytes,
            ":bitrate": src.bitrate,
            ":width": src.width,
            ":height": src.height,
            ":fps": src.fps,
            ":bit_depth": src.bit_depth,
            ":audio_channels": src.audio_channels,
            ":audio_bitrate": src.audio_bitrate,
            ":video_bitrate": src.video_bitrate,
            ":hdr": src_hdr,
            ":duration_s": duration_s,
            ":at": at,
        },
    )?)
}

/// Schreibt das Encode-Ergebnis (Ergebnis-Spalten und `encode_*`).
pub fn set_encode_result(
    conn: &Connection,
    id: i64,
    result: &MediaInfo,
    encode: &EncodeInfo,
    at: &str,
) -> Result<bool> {
    expect_one(conn.execute(
        "UPDATE videos SET
            container = :container, video_codec = :video_codec, audio_codecs = :audio_codecs,
            size_bytes = :size_bytes, bitrate = :bitrate, width = :width, height = :height,
            fps = :fps, bit_depth = :bit_depth,
            encode_profile = :profile, encode_settings = :settings,
            encoded_on = :encoded_on, encode_seconds = :seconds, updated_at = :at
         WHERE id = :id",
        named_params! {
            ":id": id,
            ":container": result.container,
            ":video_codec": result.video_codec,
            ":audio_codecs": result.audio_codecs,
            ":size_bytes": result.size_bytes,
            ":bitrate": result.bitrate,
            ":width": result.width,
            ":height": result.height,
            ":fps": result.fps,
            ":bit_depth": result.bit_depth,
            ":profile": encode.encode_profile,
            ":settings": encode.encode_settings,
            ":encoded_on": encode.encoded_on,
            ":seconds": encode.encode_seconds,
            ":at": at,
        },
    )?)
}

/// Setzt Ablageort (relativ zu `storage_root`) und Hash der abgelegten Datei.
/// `None` entfernt den Ablageort (z. B. nach dem Verschieben in den Papierkorb).
pub fn set_stored(
    conn: &Connection,
    id: i64,
    stored_path: Option<&str>,
    sha256_stored: Option<&str>,
    at: &str,
) -> Result<bool> {
    expect_one(conn.execute(
        "UPDATE videos SET stored_path = ?2, sha256_stored = ?3, updated_at = ?4 WHERE id = ?1",
        params![id, stored_path, sha256_stored, at],
    )?)
}

pub fn set_replaced_by(
    conn: &Connection,
    id: i64,
    replaced_by: Option<i64>,
    at: &str,
) -> Result<bool> {
    expect_one(conn.execute(
        "UPDATE videos SET replaced_by = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, replaced_by, at],
    )?)
}

/// Warnungen als JSON (z. B. verworfene Untertitel).
pub fn set_warnings(conn: &Connection, id: i64, warnings: Option<&str>, at: &str) -> Result<bool> {
    expect_one(conn.execute(
        "UPDATE videos SET warnings = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, warnings, at],
    )?)
}

/// Anzahl Videos je Status (Dashboard).
pub fn count_by_status(conn: &Connection) -> Result<Vec<(VideoStatus, u64)>> {
    let mut stmt =
        conn.prepare("SELECT status, COUNT(*) FROM videos GROUP BY status ORDER BY status")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Sortierfeld für die Videoliste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoSort {
    #[default]
    Id,
    CreatedAt,
    UpdatedAt,
    OriginalName,
    SizeBytes,
    SrcSizeBytes,
    DurationS,
}

impl VideoSort {
    fn column(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::CreatedAt => "created_at",
            Self::UpdatedAt => "updated_at",
            Self::OriginalName => "original_name",
            Self::SizeBytes => "size_bytes",
            Self::SrcSizeBytes => "src_size_bytes",
            Self::DurationS => "duration_s",
        }
    }
}

/// Hängend-Filter der Videosuche.
#[derive(Debug, Clone)]
pub struct StalledFilter {
    pub want: bool,
    pub now: chrono::DateTime<chrono::Utc>,
    pub policy: StuckPolicy,
}

/// Statuses hidden from the video list by default: rejects, discarded duplicates and videos
/// replaced by a duplicate (their files end up in the trash; design doc 10).
pub const HIDDEN_STATUSES: [VideoStatus; 3] = [
    VideoStatus::Rejected,
    VideoStatus::Discarded,
    VideoStatus::Replaced,
];

/// Filter für die Videosuche (Design-Doc 9, Bereich „Videos“).
#[derive(Debug, Clone, Default)]
pub struct VideoFilter {
    /// Status; leer = alle (ohne [`HIDDEN_STATUSES`], außer `include_hidden`).
    pub statuses: Vec<VideoStatus>,
    /// Also list [`HIDDEN_STATUSES`]. Only matters while `statuses` is empty: an explicit
    /// status filter always wins.
    pub include_hidden: bool,
    /// Teilstring in `original_name` oder `stored_path`.
    pub text: Option<String>,
    pub origin: Option<String>,
    pub src_video_codec: Option<String>,
    pub video_codec: Option<String>,
    pub encode_profile: Option<String>,
    pub encoded_on: Option<String>,
    /// Nur Videos dieses Künstlers (über `sort_info`).
    pub artist_id: Option<i64>,
    pub sha256: Option<String>,
    /// Inklusive Untergrenze für `created_at`.
    pub created_from: Option<String>,
    /// Exklusive Obergrenze für `created_at`.
    pub created_to: Option<String>,
    pub min_height: Option<i64>,
    pub max_height: Option<i64>,
    pub min_duration_s: Option<f64>,
    pub max_duration_s: Option<f64>,
    /// `true`: Quelle ist HDR, `false`: SDR bzw. unbekannt.
    pub hdr: Option<bool>,
    /// `true`: mindestens eine Warnung, `false`: keine.
    pub has_warnings: Option<bool>,
    /// `encode_status` (any of); empty = all.
    pub encode_statuses: Vec<EncodeStatus>,
    /// Only videos in the library (`STORED`, `UNORGANIZED`); used by the encode selection.
    pub library_only: bool,
    /// Size of the current file (result, else source) in bytes, inclusive bounds.
    pub min_size_bytes: Option<i64>,
    pub max_size_bytes: Option<i64>,
    /// Current video codec (result, else source), compared case-insensitively; any of.
    pub codecs: Vec<String>,
    /// Codecs to leave out; an unknown codec is not excluded.
    pub exclude_codecs: Vec<String>,
    /// Bits per pixel of the source (see [`BPP_EXPR`]), inclusive bounds. Unknown never matches.
    pub min_bits_per_pixel: Option<f64>,
    pub max_bits_per_pixel: Option<f64>,
    /// Hängend (`true`) bzw. nicht hängend (`false`) zum Zeitpunkt `now` nach `policy`.
    pub stalled: Option<StalledFilter>,
    pub sort: VideoSort,
    pub direction: SortDirection,
}

/// Size of the current file: the result if there is one, else the source.
const SIZE_EXPR: &str = "COALESCE(size_bytes, src_size_bytes)";
/// Current video codec, lower-case.
const CODEC_EXPR: &str = "lower(COALESCE(video_codec, src_video_codec))";
/// Source bits per pixel: `video bit rate / (width x height x fps)`, `NULL` if unknown. Same
/// order of operations as the analyzer's rule evaluation (`w * h` as integer, then `* fps`).
pub const BPP_EXPR: &str = "(CASE WHEN src_video_bitrate > 0 AND src_width > 0 AND src_height > 0 \
    AND src_fps > 0 THEN CAST(src_video_bitrate AS REAL) / \
    (CAST(src_width * src_height AS REAL) * src_fps) END)";

/// Bits per pixel of the source (Rust counterpart of [`BPP_EXPR`]); `None` if unknown.
pub fn bits_per_pixel(src: &MediaInfo) -> Option<f64> {
    let (bitrate, w, h, fps) = (src.video_bitrate?, src.width?, src.height?, src.fps?);
    if bitrate <= 0 || w <= 0 || h <= 0 || fps.is_nan() || fps <= 0.0 {
        return None;
    }
    Some(bitrate as f64 / ((w * h) as f64 * fps))
}

impl VideoFilter {
    fn to_where(&self) -> Where {
        let mut w = Where::default();
        w.any_of(
            "status",
            self.statuses.iter().map(|s| Value::Text(s.as_str().into())),
        );
        w.any_of(
            "encode_status",
            self.encode_statuses
                .iter()
                .map(|s| Value::Text(s.as_str().into())),
        );
        if !self.include_hidden && self.statuses.is_empty() {
            let list = HIDDEN_STATUSES
                .map(|s| format!("'{}'", s.as_str()))
                .join(", ");
            w.raw(
                &format!("status NOT IN ({list})"),
                std::iter::empty::<Value>(),
            );
        }
        if self.library_only {
            w.raw(
                "status IN ('STORED', 'UNORGANIZED')",
                std::iter::empty::<Value>(),
            );
        }
        if let Some(n) = self.min_size_bytes {
            w.raw(&format!("{SIZE_EXPR} >= ?"), [Value::Integer(n)]);
        }
        if let Some(n) = self.max_size_bytes {
            w.raw(&format!("{SIZE_EXPR} <= ?"), [Value::Integer(n)]);
        }
        w.any_of(
            CODEC_EXPR,
            self.codecs
                .iter()
                .map(|c| Value::Text(c.to_ascii_lowercase())),
        );
        if !self.exclude_codecs.is_empty() {
            let marks = vec!["?"; self.exclude_codecs.len()].join(", ");
            w.raw(
                &format!("({CODEC_EXPR} IS NULL OR {CODEC_EXPR} NOT IN ({marks}))"),
                self.exclude_codecs
                    .iter()
                    .map(|c| Value::Text(c.to_ascii_lowercase())),
            );
        }
        if let Some(b) = self.min_bits_per_pixel {
            w.raw(&format!("{BPP_EXPR} >= ?"), [Value::Real(b)]);
        }
        if let Some(b) = self.max_bits_per_pixel {
            w.raw(&format!("{BPP_EXPR} <= ?"), [Value::Real(b)]);
        }
        if let Some(t) = &self.text {
            w.contains_any(&["original_name", "stored_path"], t);
        }
        if let Some(v) = &self.origin {
            w.eq("origin", v.clone());
        }
        if let Some(v) = &self.src_video_codec {
            w.eq("src_video_codec", v.clone());
        }
        if let Some(v) = &self.video_codec {
            w.eq("video_codec", v.clone());
        }
        if let Some(v) = &self.encode_profile {
            w.eq("encode_profile", v.clone());
        }
        if let Some(v) = &self.encoded_on {
            w.eq("encoded_on", v.clone());
        }
        if let Some(a) = self.artist_id {
            w.raw(
                "id IN (SELECT video_id FROM sort_info WHERE artist_id = ?)",
                [Value::Integer(a)],
            );
        }
        if let Some(h) = &self.sha256 {
            w.raw(
                "(sha256_original = ? OR sha256_stored = ?)",
                [Value::Text(h.clone()), Value::Text(h.clone())],
            );
        }
        if let Some(t) = &self.created_from {
            w.raw("created_at >= ?", [Value::Text(t.clone())]);
        }
        if let Some(t) = &self.created_to {
            w.raw("created_at < ?", [Value::Text(t.clone())]);
        }
        if let Some(h) = self.min_height {
            w.raw("COALESCE(height, src_height) >= ?", [Value::Integer(h)]);
        }
        if let Some(h) = self.max_height {
            w.raw("COALESCE(height, src_height) <= ?", [Value::Integer(h)]);
        }
        if let Some(d) = self.min_duration_s {
            w.raw("duration_s >= ?", [Value::Real(d)]);
        }
        if let Some(d) = self.max_duration_s {
            w.raw("duration_s <= ?", [Value::Real(d)]);
        }
        match self.hdr {
            Some(true) => w.raw(
                "(src_hdr IS NOT NULL AND src_hdr <> 'sdr')",
                std::iter::empty::<Value>(),
            ),
            Some(false) => w.raw(
                "(src_hdr IS NULL OR src_hdr = 'sdr')",
                std::iter::empty::<Value>(),
            ),
            None => {}
        }
        match self.has_warnings {
            Some(true) => w.raw(
                "(warnings IS NOT NULL AND warnings <> '[]')",
                std::iter::empty::<Value>(),
            ),
            Some(false) => w.raw(
                "(warnings IS NULL OR warnings = '[]')",
                std::iter::empty::<Value>(),
            ),
            None => {}
        }
        if let Some(f) = &self.stalled {
            match (super::stalled::condition(f.now, &f.policy), f.want) {
                (Some((cond, params)), true) => w.raw(&cond, params),
                (Some((cond, params)), false) => w.raw(&format!("NOT {cond}"), params),
                (None, true) => w.raw("0 = 1", std::iter::empty::<Value>()),
                (None, false) => {}
            }
        }
        w
    }
}

/// Das Video, das `id` ersetzt hat (`replaced_by = id`), falls es eines gibt.
pub fn replaced_by_target(conn: &Connection, id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM videos WHERE replaced_by = ?1 ORDER BY id LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Number of matching videos and the total size of their current files (result, else source).
pub fn count_and_size(conn: &Connection, filter: &VideoFilter) -> Result<(u64, i64)> {
    let w = filter.to_where();
    let (count, size): (i64, i64) = conn.query_row(
        &format!(
            "SELECT COUNT(*), COALESCE(SUM({SIZE_EXPR}), 0) FROM videos{}",
            w.sql()
        ),
        rusqlite::params_from_iter(w.params.iter()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((count as u64, size))
}

/// A video selected by [`ids_matching`].
#[derive(Debug, Clone, PartialEq)]
pub struct VideoRef {
    pub id: i64,
    pub correlation_id: String,
    pub status: VideoStatus,
    pub encode_status: EncodeStatus,
}

/// Up to `limit` matches ordered by ID (the caller passes its maximum plus one to detect
/// "too many").
pub fn ids_matching(conn: &Connection, filter: &VideoFilter, limit: u32) -> Result<Vec<VideoRef>> {
    let w = filter.to_where();
    let mut params = w.params.clone();
    params.push(Value::Integer(i64::from(limit)));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, correlation_id, status, encode_status FROM videos{} ORDER BY id LIMIT ?",
        w.sql()
    ))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params.iter()), |r| {
            Ok(VideoRef {
                id: r.get(0)?,
                correlation_id: r.get(1)?,
                status: r.get(2)?,
                encode_status: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Seitenweise Videosuche.
pub fn list(conn: &Connection, filter: &VideoFilter, page: PageRequest) -> Result<Page<Video>> {
    let dir = filter.direction.sql();
    let order = match filter.sort {
        VideoSort::Id => format!("id {dir}"),
        other => format!("{} {dir} NULLS LAST, id {dir}", other.column()),
    };
    fetch_page(
        conn,
        "videos",
        COLUMNS,
        &filter.to_where(),
        &order,
        page,
        map_row,
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::testutil;

    pub(crate) fn new_video(corr: &str) -> NewVideo {
        NewVideo {
            correlation_id: corr.into(),
            original_name: format!("{corr}.mkv"),
            origin: "manual".into(),
            origin_ref: None,
            status: VideoStatus::Ingested,
            sha256_original: format!("sha-{corr}"),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        }
    }

    pub(crate) fn add(conn: &Connection, corr: &str) -> i64 {
        insert(conn, &new_video(corr)).unwrap()
    }

    #[test]
    fn status_roundtrip() {
        for s in VideoStatus::ALL {
            assert_eq!(s.as_str().parse::<VideoStatus>().unwrap(), s);
        }
        assert!("nope".parse::<VideoStatus>().is_err());
    }

    #[test]
    fn encode_status_roundtrip_and_set() {
        for s in EncodeStatus::ALL {
            assert_eq!(s.as_str().parse::<EncodeStatus>().unwrap(), s);
        }
        assert_eq!(EncodeStatus::NotEncoded.as_str(), "NONE");
        assert!("nope".parse::<EncodeStatus>().is_err());
        let conn = testutil::conn();
        let id = add(&conn, "c1");
        let v = get(&conn, id).unwrap().unwrap();
        assert_eq!(v.encode_status, EncodeStatus::NotEncoded);
        assert_eq!((v.encode_status_event_id, v.encode_detail), (None, None));
        assert!(
            set_encode_status(
                &conn,
                id,
                EncodeStatus::Failed,
                Some("boom"),
                "t",
                Some("e1")
            )
            .unwrap()
        );
        let v = get(&conn, id).unwrap().unwrap();
        assert_eq!(v.encode_status, EncodeStatus::Failed);
        assert_eq!(v.encode_status_event_id.as_deref(), Some("e1"));
        assert_eq!(v.encode_detail.as_deref(), Some("boom"));
    }

    #[test]
    fn insert_is_idempotent_and_get_works() {
        let conn = testutil::conn();
        let id = add(&conn, "c1");
        let mut again = new_video("c1");
        again.original_name = "other.mkv".into();
        assert_eq!(insert(&conn, &again).unwrap(), id);
        let v = get(&conn, id).unwrap().unwrap();
        assert_eq!(v.original_name, "c1.mkv");
        assert_eq!(v.status, VideoStatus::Ingested);
        assert_eq!(v.created_at, v.updated_at);
        assert_eq!(get_by_correlation(&conn, "c1").unwrap().unwrap().id, id);
        assert!(get(&conn, 999).unwrap().is_none());
        assert!(get_by_correlation(&conn, "x").unwrap().is_none());
    }

    #[test]
    fn invalid_status_in_db_is_an_error() {
        let conn = testutil::conn();
        let id = add(&conn, "c1");
        conn.execute("UPDATE videos SET status = 'BOGUS' WHERE id = ?1", [id])
            .unwrap();
        assert!(get(&conn, id).is_err());
    }

    #[test]
    fn updates() {
        let conn = testutil::conn();
        let id = add(&conn, "c1");
        let t = "2026-01-02T00:00:00.000Z";

        assert!(set_status(&conn, id, VideoStatus::Probed, t, Some("EV1")).unwrap());
        assert_eq!(
            get(&conn, id).unwrap().unwrap().status_event_id.as_deref(),
            Some("EV1")
        );
        assert!(set_status(&conn, id, VideoStatus::Probed, t, None).unwrap());
        assert_eq!(get(&conn, id).unwrap().unwrap().status_event_id, None);
        assert!(!set_status(&conn, 999, VideoStatus::Probed, t, None).unwrap());

        let src = MediaInfo {
            container: Some("mkv".into()),
            video_codec: Some("h264".into()),
            audio_codecs: Some(r#"["aac"]"#.into()),
            size_bytes: Some(1000),
            bitrate: Some(8000),
            width: Some(1920),
            height: Some(1080),
            fps: Some(25.0),
            bit_depth: Some(8),
            audio_channels: Some(6),
            audio_bitrate: Some(384_000),
            video_bitrate: Some(4_488_000),
        };
        assert!(set_source_info(&conn, id, &src, Some("sdr"), Some(60.5), t).unwrap());

        // The rates are source-only: result columns do not carry them.
        let res = MediaInfo {
            container: Some("mp4".into()),
            video_codec: Some("av1".into()),
            size_bytes: Some(400),
            audio_channels: None,
            audio_bitrate: None,
            video_bitrate: None,
            ..src.clone()
        };
        let enc = EncodeInfo {
            encode_profile: Some("av1-svt-essential".into()),
            encode_settings: Some(r#"{"crf":30}"#.into()),
            encoded_on: Some("encoder@macmini".into()),
            encode_seconds: Some(12.5),
        };
        assert!(set_encode_result(&conn, id, &res, &enc, t).unwrap());
        assert!(set_stored(&conn, id, Some("library/A/a.mp4"), Some("sha-out"), t).unwrap());
        assert!(set_warnings(&conn, id, Some(r#"["subs dropped"]"#), t).unwrap());

        let id2 = add(&conn, "c2");
        assert!(set_replaced_by(&conn, id, Some(id2), t).unwrap());

        let v = get(&conn, id).unwrap().unwrap();
        assert_eq!(v.status, VideoStatus::Probed);
        assert_eq!(v.source, src);
        assert_eq!(v.src_hdr.as_deref(), Some("sdr"));
        assert_eq!(v.duration_s, Some(60.5));
        assert_eq!(v.result, res);
        assert_eq!(v.encode, enc);
        assert_eq!(v.stored_path.as_deref(), Some("library/A/a.mp4"));
        assert_eq!(v.sha256_stored.as_deref(), Some("sha-out"));
        assert_eq!(v.replaced_by, Some(id2));
        assert_eq!(v.warnings.as_deref(), Some(r#"["subs dropped"]"#));
        assert_eq!(v.updated_at, t);
        assert_eq!(
            get_by_stored_path(&conn, "library/A/a.mp4")
                .unwrap()
                .unwrap()
                .id,
            id
        );

        // Direct children only; sibling `library/A2` and sub-folders are excluded.
        let id3 = add(&conn, "c3");
        let id4 = add(&conn, "c4");
        let id5 = add(&conn, "c5");
        set_stored(&conn, id3, Some("library/A/b.mp4"), None, t).unwrap();
        set_stored(&conn, id4, Some("library/A/sub/c.mp4"), None, t).unwrap();
        set_stored(&conn, id5, Some("library/A2/d.mp4"), None, t).unwrap();
        let mut in_dir = stored_paths_in_dir(&conn, "library/A").unwrap();
        in_dir.sort();
        assert_eq!(
            in_dir,
            vec![
                (id, "library/A/a.mp4".to_string()),
                (id3, "library/A/b.mp4".to_string())
            ]
        );

        // stored_path ist UNIQUE.
        assert!(set_stored(&conn, id2, Some("library/A/a.mp4"), None, t).is_err());
        // replaced_by ist ein Fremdschlüssel.
        assert!(set_replaced_by(&conn, id, Some(999), t).is_err());
    }

    #[test]
    fn find_by_sha_and_count_by_status() {
        let conn = testutil::conn();
        let a = add(&conn, "c1");
        let mut nv = new_video("c2");
        nv.sha256_original = "sha-c1".into();
        let b = insert(&conn, &nv).unwrap();
        add(&conn, "c3");
        set_status(&conn, b, VideoStatus::Duplicate, "t", None).unwrap();
        let found: Vec<_> = find_by_sha256_original(&conn, "sha-c1")
            .unwrap()
            .into_iter()
            .map(|v| v.id)
            .collect();
        assert_eq!(found, [a, b]);
        let counts = count_by_status(&conn).unwrap();
        assert_eq!(
            counts,
            [(VideoStatus::Duplicate, 1), (VideoStatus::Ingested, 2)]
        );
    }

    #[test]
    fn list_filters_sorts_and_pages() {
        let conn = testutil::conn();
        let a = add(&conn, "alpha");
        let b = add(&conn, "beta_100%");
        let c = add(&conn, "gamma");
        set_status(
            &conn,
            c,
            VideoStatus::Stored,
            "2026-01-03T00:00:00.000Z",
            None,
        )
        .unwrap();
        let src = MediaInfo {
            video_codec: Some("hevc".into()),
            height: Some(2160),
            size_bytes: Some(5),
            ..Default::default()
        };
        set_source_info(&conn, b, &src, None, Some(10.0), "t").unwrap();
        set_stored(&conn, c, Some("library/G/Gamma - x.mp4"), None, "t").unwrap();
        conn.execute(
            "UPDATE videos SET created_at = '2026-02-01T00:00:00.000Z' WHERE id = ?1",
            [c],
        )
        .unwrap();

        let ids = |f: &VideoFilter| -> Vec<i64> {
            list(&conn, f, PageRequest::default())
                .unwrap()
                .items
                .into_iter()
                .map(|v| v.id)
                .collect()
        };

        assert_eq!(ids(&VideoFilter::default()), [c, b, a]);
        assert_eq!(
            ids(&VideoFilter {
                statuses: vec![VideoStatus::Stored, VideoStatus::Rejected],
                ..Default::default()
            }),
            [c]
        );
        assert_eq!(
            ids(&VideoFilter {
                text: Some("GAMMA -".into()),
                ..Default::default()
            }),
            [c],
            "matches stored_path, case-insensitive"
        );
        assert_eq!(
            ids(&VideoFilter {
                text: Some("100%".into()),
                ..Default::default()
            }),
            [b]
        );
        assert_eq!(
            ids(&VideoFilter {
                text: Some("alph_".into()),
                ..Default::default()
            }),
            Vec::<i64>::new(),
            "underscore is literal"
        );
        assert_eq!(
            ids(&VideoFilter {
                src_video_codec: Some("hevc".into()),
                min_height: Some(1080),
                ..Default::default()
            }),
            [b]
        );
        assert_eq!(
            ids(&VideoFilter {
                created_from: Some("2026-01-15T00:00:00.000Z".into()),
                ..Default::default()
            }),
            [c]
        );
        assert_eq!(
            ids(&VideoFilter {
                created_to: Some("2026-01-15T00:00:00.000Z".into()),
                direction: SortDirection::Asc,
                ..Default::default()
            }),
            [a, b]
        );
        assert_eq!(
            ids(&VideoFilter {
                sha256: Some("sha-alpha".into()),
                ..Default::default()
            }),
            [a]
        );
        assert_eq!(
            ids(&VideoFilter {
                sort: VideoSort::OriginalName,
                direction: SortDirection::Asc,
                ..Default::default()
            }),
            [a, b, c]
        );
        assert_eq!(
            ids(&VideoFilter {
                sort: VideoSort::SrcSizeBytes,
                direction: SortDirection::Desc,
                ..Default::default()
            }),
            [b, c, a],
            "NULLs last"
        );

        let p = list(&conn, &VideoFilter::default(), PageRequest::new(1, 1)).unwrap();
        assert_eq!(p.total, 3);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].id, b);
    }
    #[test]
    fn list_hides_rejected_discarded_replaced_by_default() {
        let conn = testutil::conn();
        let t = "2026-01-01T00:00:00.000Z";
        let mut ids = Vec::new();
        for (n, s) in [
            VideoStatus::Stored,
            VideoStatus::Duplicate,
            VideoStatus::Rejected,
            VideoStatus::Discarded,
            VideoStatus::Replaced,
        ]
        .into_iter()
        .enumerate()
        {
            let id = add(&conn, &format!("hidden{n}"));
            set_status(&conn, id, s, t, None).unwrap();
            ids.push(id);
        }
        let [stored, dup, rejected, discarded, replaced] = ids[..] else {
            unreachable!()
        };
        let page = |f: &VideoFilter, req| list(&conn, f, req).unwrap();
        let mut got = ids_of(&conn, &VideoFilter::default());
        got.sort_unstable();
        assert_eq!(got, [stored, dup]);
        assert_eq!(
            page(&VideoFilter::default(), PageRequest::default()).total,
            2
        );
        let all = VideoFilter {
            include_hidden: true,
            ..Default::default()
        };
        assert_eq!(
            ids_of(&conn, &all),
            [stored, dup, rejected, discarded, replaced]
        );
        assert_eq!(
            ids_of(
                &conn,
                &VideoFilter {
                    statuses: vec![VideoStatus::Rejected],
                    ..Default::default()
                }
            ),
            [rejected],
            "explicit status wins without include_hidden"
        );
        assert_eq!(
            ids_of(
                &conn,
                &VideoFilter {
                    text: Some("hidden2".into()),
                    ..Default::default()
                }
            ),
            Vec::<i64>::new(),
            "combines with q"
        );
        // Pagination and total follow the filter.
        let p = page(&VideoFilter::default(), PageRequest::new(1, 1));
        assert_eq!((p.total, p.items.len()), (2, 1));
        let p = page(&all, PageRequest::new(1, 1));
        assert_eq!((p.total, p.items.len()), (5, 1));
    }

    /// Drei Videos: a (720p, 30 s, SDR, ohne Warnung), b (2160p, 120 s, HDR10, Warnung),
    /// c (ohne Probe).
    fn probed_trio(conn: &Connection) -> (i64, i64, i64) {
        let (a, b, c) = (add(conn, "a"), add(conn, "b"), add(conn, "c"));
        let m = |h| MediaInfo {
            height: Some(h),
            ..Default::default()
        };
        set_source_info(conn, a, &m(720), Some("sdr"), Some(30.0), "t").unwrap();
        set_source_info(conn, b, &m(2160), Some("HDR10"), Some(120.0), "t").unwrap();
        set_warnings(conn, b, Some(r#"[{"code":"x","message":"y"}]"#), "t").unwrap();
        set_warnings(conn, a, Some("[]"), "t").unwrap();
        (a, b, c)
    }

    fn ids_of(conn: &Connection, f: &VideoFilter) -> Vec<i64> {
        let mut f = f.clone();
        f.direction = SortDirection::Asc;
        list(conn, &f, PageRequest::default())
            .unwrap()
            .items
            .into_iter()
            .map(|v| v.id)
            .collect()
    }

    #[test]
    fn filter_max_height() {
        let conn = testutil::conn();
        let (a, _, _) = probed_trio(&conn);
        let f = VideoFilter {
            max_height: Some(1080),
            ..Default::default()
        };
        assert_eq!(ids_of(&conn, &f), [a]);
    }

    #[test]
    fn filter_duration_range() {
        let conn = testutil::conn();
        let (a, b, _) = probed_trio(&conn);
        let f = |min, max| VideoFilter {
            min_duration_s: min,
            max_duration_s: max,
            ..Default::default()
        };
        assert_eq!(ids_of(&conn, &f(Some(60.0), None)), [b]);
        assert_eq!(ids_of(&conn, &f(None, Some(60.0))), [a]);
        assert_eq!(ids_of(&conn, &f(Some(30.0), Some(120.0))), [a, b]);
    }

    #[test]
    fn filter_hdr_true_false() {
        let conn = testutil::conn();
        let (a, b, c) = probed_trio(&conn);
        let f = |hdr| VideoFilter {
            hdr,
            ..Default::default()
        };
        assert_eq!(ids_of(&conn, &f(Some(true))), [b]);
        assert_eq!(ids_of(&conn, &f(Some(false))), [a, c]);
    }

    #[test]
    fn filter_has_warnings() {
        let conn = testutil::conn();
        let (a, b, c) = probed_trio(&conn);
        let f = |w| VideoFilter {
            has_warnings: w,
            ..Default::default()
        };
        assert_eq!(ids_of(&conn, &f(Some(true))), [b]);
        assert_eq!(ids_of(&conn, &f(Some(false))), [a, c]);
    }

    #[test]
    fn replaced_by_target_finds_predecessor() {
        let conn = testutil::conn();
        let (a, b) = (add(&conn, "old"), add(&conn, "new"));
        assert_eq!(replaced_by_target(&conn, b).unwrap(), None);
        set_replaced_by(&conn, a, Some(b), "t").unwrap();
        assert_eq!(replaced_by_target(&conn, b).unwrap(), Some(a));
    }
}
