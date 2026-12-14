//! Feldweise Projektion je Event-Typ auf `videos`, `vpdq_frames` und `rejects`.

use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use vp_common::generated::{
    EncodeCompletedV1, Envelope, JobRetryV1, JobStage, LibraryReencodedV1,
    LibraryReencodedV1Outcome, ProbeInfo, ServiceName, SortCompletedV1, SortUnorganizedV1,
    VerifyCompletedV1, VideoHashedV1, VideoIngestedV1, VideoProbedV1, VideoRejectedV1, Warning,
};

use super::ProjectionError;
use super::state::STORED_STATES;
use crate::db::DbError;
use crate::db::events;
use crate::db::frames::{self, PDQ_HASH_LEN, VpdqFrame};
use crate::db::rejects::{self, NewReject, RejectResolution};
use crate::db::videos::{self, EncodeInfo, MediaInfo, NewVideo, Video, VideoStatus};

pub(super) struct Ctx<'a> {
    pub tx: &'a Connection,
    pub env: &'a Envelope,
    pub data: &'a Value,
    /// Video vor Anwendung des Events.
    pub video: Option<&'a Video>,
    pub at: String,
    /// Sorter naming rules (alias keys).
    pub naming: &'a crate::naming::Naming,
}

impl Ctx<'_> {
    fn video_key(&self) -> Option<&str> {
        self.data.get("video_id").and_then(Value::as_str)
    }

    /// Aktueller Stand des Videos (nach bereits angewendeten Feldänderungen).
    pub fn current(&self) -> Result<Option<Video>, ProjectionError> {
        match self.video_key() {
            Some(k) => Ok(videos::get_by_correlation(self.tx, k)?),
            None => Ok(None),
        }
    }

    pub fn parse<T: DeserializeOwned>(&self) -> Option<T> {
        match serde_json::from_value(self.data.clone()) {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!(event = %*self.env.id, r#type = %*self.env.type_, error = %e,
                    "invalid payload; event stored only");
                None
            }
        }
    }

    pub fn require_video(&self) -> Option<&Video> {
        if self.video.is_none() {
            tracing::warn!(event = %*self.env.id, r#type = %*self.env.type_,
                "unknown video; event stored only");
        }
        self.video
    }

    fn push_warning(&self, video_id: i64, warning: Value) -> Result<(), ProjectionError> {
        self.push_warning_inner(video_id, warning, false)
    }

    /// Wie `push_warning`, aber ein inhaltsgleicher Eintrag wird nicht doppelt angelegt
    /// (Idempotenz bei gleichem Inhalt unter neuer Event-ID).
    pub fn push_warning_once(&self, video_id: i64, warning: Value) -> Result<(), ProjectionError> {
        self.push_warning_inner(video_id, warning, true)
    }

    fn push_warning_inner(
        &self,
        video_id: i64,
        warning: Value,
        dedupe: bool,
    ) -> Result<(), ProjectionError> {
        let Some(v) = videos::get(self.tx, video_id)? else {
            return Ok(());
        };
        let mut list: Vec<Value> = v
            .warnings
            .as_deref()
            .and_then(|w| serde_json::from_str(w).ok())
            .unwrap_or_default();
        if dedupe && list.contains(&warning) {
            return Ok(());
        }
        list.push(warning);
        videos::set_warnings(
            self.tx,
            video_id,
            Some(&Value::Array(list).to_string()),
            &self.at,
        )?;
        Ok(())
    }

    /// Records a forbidden `encode_status` transition in `videos.warnings`.
    pub fn invalid_encode_transition(
        &self,
        from: crate::db::videos::EncodeStatus,
        to: crate::db::videos::EncodeStatus,
    ) -> Result<(), ProjectionError> {
        if let Some(v) = self.video {
            self.push_warning(
                v.id,
                json!({
                    "kind": "invalid_encode_transition",
                    "event_id": (*self.env.id).clone(),
                    "type": (*self.env.type_).clone(),
                    "from": from.to_string(),
                    "to": to.to_string(),
                }),
            )?;
        }
        Ok(())
    }

    /// Hält einen verbotenen Übergang in `videos.warnings` fest.
    pub fn invalid_transition(
        &self,
        from: Option<VideoStatus>,
        to: VideoStatus,
    ) -> Result<(), ProjectionError> {
        if let Some(v) = self.video {
            self.push_warning(
                v.id,
                json!({
                    "kind": "invalid_transition",
                    "event_id": (*self.env.id).clone(),
                    "type": (*self.env.type_).clone(),
                    "from": super::status_name(from),
                    "to": to.to_string(),
                }),
            )?;
        }
        Ok(())
    }
}

fn host_of(env: &Envelope) -> Option<String> {
    env.source.split_once('@').map(|(_, h)| h.to_owned())
}

/// Best audio stream and video bit rate use the shared `vp_common::probe` rules. The generated
/// event type is converted via serde; a failure leaves the three fields `None` and never stops
/// the projection.
fn source_rates(p: &ProbeInfo) -> (Option<i64>, Option<i64>, Option<i64>) {
    let common = match serde_json::to_value(p)
        .and_then(serde_json::from_value::<vp_common::probe::ProbeInfo>)
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "cannot convert probe info; src_audio_*/src_video_bitrate stay NULL");
            return (None, None, None);
        }
    };
    let best = common.best_audio_stream();
    (
        best.and_then(|a| a.channels).map(i64::from),
        best.and_then(|a| a.bitrate).map(|b| b as i64),
        common.video_bit_rate().map(|b| b as i64),
    )
}

fn media(p: &ProbeInfo) -> MediaInfo {
    let (audio_channels, audio_bitrate, video_bitrate) = source_rates(p);
    let codecs: Vec<&str> = p.audio_streams.iter().map(|a| a.codec.as_str()).collect();
    MediaInfo {
        container: Some(p.container.to_string()),
        video_codec: Some(p.video_codec.to_string()),
        audio_codecs: Some(codecs.join(",")),
        size_bytes: Some(p.size_bytes as i64),
        bitrate: p.bitrate.map(|b| b as i64),
        width: Some(p.width.get() as i64),
        height: Some(p.height.get() as i64),
        fps: p.fps,
        bit_depth: p.bit_depth.map(|b| b.get() as i64),
        audio_channels,
        audio_bitrate,
        video_bitrate,
    }
}

fn decode_hash(hex: &str) -> Option<[u8; PDQ_HASH_LEN]> {
    if hex.len() != PDQ_HASH_LEN * 2 {
        return None;
    }
    let mut out = [0u8; PDQ_HASH_LEN];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Wendet die Feldänderungen des Events an. `false`: nichts angewendet (Status bleibt).
pub(super) fn dispatch(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    // A sort retry (#212) leaves a REJECTED video: its open rejects are done.
    if let Some(v) = c.video
        && v.status == VideoStatus::Rejected
        && matches!(c.env.type_.as_str(), "sort.completed" | "sort.unorganized")
    {
        rejects::resolve_open_for_video(c.tx, v.id, RejectResolution::Retried)?;
    }
    match c.env.type_.as_str() {
        "video.ingested" => ingested(c),
        "video.probed" => probed(c),
        "video.hashed" => hashed(c),
        "encode.completed" => encode_completed(c),
        "verify.completed" => verify_completed(c),
        "sort.completed" => sort_completed(c),
        "sort.unorganized" => sort_unorganized(c),
        "library.reencoded" => library_reencoded(c),
        "video.rejected" => rejected(c),
        "encode.requested" => encode_requested(c),
        "job.retry" => job_retry(c),
        _ => Ok(true),
    }
}

fn ingested(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let Some(p) = c.parse::<VideoIngestedV1>() else {
        return Ok(false);
    };
    videos::insert(
        c.tx,
        &NewVideo {
            correlation_id: p.video_id.to_string(),
            original_name: p.original_name.to_string(),
            origin: p.origin.to_string(),
            origin_ref: p.origin_ref.map(|r| r.to_string()),
            status: VideoStatus::Ingested,
            sha256_original: p.sha256.to_string(),
            created_at: c.at.clone(),
        },
    )?;
    Ok(true)
}

fn probed(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<VideoProbedV1>()) else {
        return Ok(false);
    };
    let hdr = p.probe.hdr.to_string();
    videos::set_source_info(
        c.tx,
        v.id,
        &media(&p.probe),
        Some(&hdr),
        Some(p.probe.duration_s),
        &c.at,
    )?;
    Ok(true)
}

fn hashed(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<VideoHashedV1>()) else {
        return Ok(false);
    };
    let mut rows = Vec::with_capacity(p.frames.len());
    for f in &p.frames {
        let Some(hash) = decode_hash(&f.pdq_hash) else {
            tracing::warn!(event = %*c.env.id, "invalid pdq_hash; event stored only");
            return Ok(false);
        };
        rows.push(VpdqFrame {
            frame_number: f.frame_number as i64,
            timestamp_s: f.timestamp_s,
            quality: f.quality,
            pdq_hash: hash,
        });
    }
    match &p.chunk {
        Some(ch) if ch.index > 0 => frames::insert_many(c.tx, v.id, &rows)?,
        _ => frames::replace_for_video(c.tx, v.id, &rows)?,
    };
    Ok(true)
}

fn encode_completed(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<EncodeCompletedV1>()) else {
        return Ok(false);
    };
    // v0.7: the result only becomes valid with `library.reencoded`.
    if STORED_STATES.contains(&v.status) {
        return Ok(true);
    }
    let result = MediaInfo {
        size_bytes: Some(p.size_bytes as i64),
        ..v.result.clone()
    };
    let encode = EncodeInfo {
        encode_profile: Some(p.profile.to_string()),
        encode_settings: Some(serde_json::to_value(&p.settings)?.to_string()),
        encoded_on: host_of(c.env),
        encode_seconds: Some(p.encode_seconds),
    };
    videos::set_encode_result(c.tx, v.id, &result, &encode, &c.at)?;
    Ok(true)
}

fn verify_completed(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<VerifyCompletedV1>()) else {
        return Ok(false);
    };
    if STORED_STATES.contains(&v.status) {
        return Ok(true);
    }
    let encode = EncodeInfo {
        encode_profile: Some(p.profile.to_string()),
        encode_settings: Some(serde_json::to_value(&p.settings)?.to_string()),
        encoded_on: v.encode.encoded_on.clone(),
        encode_seconds: Some(p.encode_seconds),
    };
    videos::set_encode_result(c.tx, v.id, &media(&p.result), &encode, &c.at)?;
    videos::set_stored(c.tx, v.id, v.stored_path.as_deref(), Some(&p.sha256), &c.at)?;
    for w in &p.warnings {
        c.push_warning(
            v.id,
            json!({"code": w.code.to_string(), "message": w.message.to_string()}),
        )?;
    }
    Ok(true)
}

/// Fields shared by `sort.completed` and `sort.unorganized`.
struct Placed {
    path: String,
    replaced_video_id: Option<String>,
    /// v0.7 only: hash of the stored file.
    sha256: Option<String>,
    /// v0.7 only: metadata of the stored file.
    result: Option<ProbeInfo>,
    warnings: Vec<Warning>,
}

fn sort_completed(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let Some(p) = c.parse::<SortCompletedV1>() else {
        return Ok(false);
    };
    placed(
        c,
        Placed {
            path: p.path.to_string(),
            replaced_video_id: p.replaced_video_id.map(|id| id.to_string()),
            sha256: p.sha256.map(|h| h.to_string()),
            result: p.result,
            warnings: p.warnings,
        },
    )
}

fn sort_unorganized(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let Some(p) = c.parse::<SortUnorganizedV1>() else {
        return Ok(false);
    };
    placed(
        c,
        Placed {
            path: p.path.to_string(),
            replaced_video_id: p.replaced_video_id.map(|id| id.to_string()),
            sha256: p.sha256.map(|h| h.to_string()),
            result: p.result,
            warnings: p.warnings,
        },
    )
}

fn placed(c: &Ctx<'_>, p: Placed) -> Result<bool, ProjectionError> {
    let Some(v) = c.require_video() else {
        return Ok(false);
    };
    if let Some(old_id) = &p.replaced_video_id {
        let old = videos::get_by_correlation(c.tx, old_id)?;
        match old {
            Some(old) if old.status == VideoStatus::Stored => {
                if old.stored_path.as_deref() == Some(p.path.as_str()) {
                    // stored_path ist eindeutig: der Pfad wandert zum neuen Video.
                    videos::set_stored(c.tx, old.id, None, old.sha256_stored.as_deref(), &c.at)?;
                }
                videos::set_status(c.tx, old.id, VideoStatus::Replaced, &c.at, Some(&c.env.id))?;
                videos::set_replaced_by(c.tx, old.id, Some(v.id), &c.at)?;
            }
            other => {
                tracing::warn!(event = %*c.env.id, "replaced video missing or not STORED");
                if let Some(old) = other {
                    c.push_warning(
                        old.id,
                        json!({
                            "kind": "invalid_transition",
                            "event_id": (*c.env.id).clone(),
                            "type": (*c.env.type_).clone(),
                            "from": old.status.to_string(),
                            "to": VideoStatus::Replaced.to_string(),
                        }),
                    )?;
                }
            }
        }
    }
    let sha = p.sha256.as_deref().or(v.sha256_stored.as_deref());
    videos::set_stored(c.tx, v.id, Some(&p.path), sha, &c.at)?;
    if let Some(result) = &p.result {
        // The result columns describe the stored file; `encode_*` stay as they are.
        videos::set_encode_result(c.tx, v.id, &media(result), &v.encode, &c.at)?;
    }
    push_warnings(c, v.id, &p.warnings)?;
    Ok(true)
}

fn push_warnings(c: &Ctx<'_>, video_id: i64, list: &[Warning]) -> Result<(), ProjectionError> {
    for w in list {
        c.push_warning_once(
            video_id,
            json!({"code": w.code.to_string(), "message": w.message.to_string()}),
        )?;
    }
    Ok(())
}

/// `library.reencoded`: `applied` swaps in the encoded file (path, hash, result columns,
/// `encode_*`); `discarded` leaves the library file alone. `encode_status` follows in
/// `projection::project_encode_status`.
fn library_reencoded(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let (Some(v), Some(p)) = (c.require_video(), c.parse::<LibraryReencodedV1>()) else {
        return Ok(false);
    };
    if p.outcome == LibraryReencodedV1Outcome::Discarded {
        return Ok(true);
    }
    if !STORED_STATES.contains(&v.status) {
        tracing::warn!(event = %*c.env.id, status = %v.status, "library.reencoded for a video that is not stored; event stored only");
        return Ok(false);
    }
    let (Some(path), Some(sha), Some(result), Some(settings)) =
        (&p.path, &p.sha256, &p.result, &p.settings)
    else {
        tracing::warn!(event = %*c.env.id, "library.reencoded applied without path/sha256/result/settings; event stored only");
        return Ok(false);
    };
    match videos::set_stored(c.tx, v.id, Some(path.as_str()), Some(sha.as_str()), &c.at) {
        Ok(_) => {}
        Err(DbError::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            tracing::warn!(event = %*c.env.id, video = v.id, "library.reencoded: target path already in use");
            c.push_warning_once(
                v.id,
                json!({"kind": "path_conflict", "type": "library.reencoded", "to": path.to_string()}),
            )?;
        }
        Err(e) => return Err(e.into()),
    }
    let encoded_on = events::last_source_of_type(
        c.tx,
        &v.correlation_id,
        "encode.completed",
        &c.at,
        &c.env.id,
    )?
    .and_then(|s| s.split_once('@').map(|(_, h)| h.to_owned()));
    let encode = EncodeInfo {
        encode_profile: Some(p.profile.to_string()),
        encode_settings: Some(serde_json::to_value(settings)?.to_string()),
        encoded_on,
        encode_seconds: p.encode_seconds,
    };
    videos::set_encode_result(c.tx, v.id, &media(result), &encode, &c.at)?;
    push_warnings(c, v.id, &p.warnings)?;
    Ok(true)
}

fn rejected(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let Some(p) = c.parse::<VideoRejectedV1>() else {
        return Ok(false);
    };
    // A repeated sort reject after a retry (#212) replaces the earlier open one.
    if let Some(v) = c.video
        && v.status == VideoStatus::Rejected
        && p.service == ServiceName::Sorter
    {
        rejects::resolve_open_for_video(c.tx, v.id, RejectResolution::Retried)?;
    }
    rejects::insert(
        c.tx,
        &NewReject {
            video_id: c.video.map(|v| v.id),
            file_path: p.path.to_string(),
            reason_code: p.reason.to_string(),
            reason_detail: p.detail,
            service: p.service.to_string(),
            event_id: Some((*c.env.id).clone()),
            created_at: c.at.clone(),
        },
    )?;
    Ok(true)
}

/// `encode.requested` auf ein abgewiesenes Video (Wiederholung, #127): offene Rejects sind
/// damit erledigt. Gilt nur beim Übergang aus `REJECTED`; bei erneuter Zustellung ist der Status
/// schon weiter und nichts ändert sich.
fn encode_requested(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    if let Some(v) = c.video
        && v.status == VideoStatus::Rejected
    {
        rejects::resolve_open_for_video(c.tx, v.id, RejectResolution::Retried)?;
    }
    Ok(true)
}

/// `job.retry` with stage `encode`, `ingest`, `probe` or `hash` on a rejected video: the open
/// rejects are done and the state machine moves the video back (`ENCODE_QUEUED`, `INGESTED`,
/// `PROBED`; #427). Other retries change nothing here.
fn job_retry(c: &Ctx<'_>) -> Result<bool, ProjectionError> {
    let Some(p) = c.parse::<JobRetryV1>() else {
        return Ok(false);
    };
    if matches!(
        p.stage,
        JobStage::Encode | JobStage::Ingest | JobStage::Probe | JobStage::Hash
    ) && let Some(v) = c.video
        && v.status == VideoStatus::Rejected
    {
        rejects::resolve_open_for_video(c.tx, v.id, RejectResolution::Retried)?;
    }
    Ok(true)
}
