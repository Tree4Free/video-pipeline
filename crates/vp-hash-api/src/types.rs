//! Request and response bodies (JSON).
//!
//! Unknown fields are ignored when reading, so later minor versions can add optional
//! fields without breaking older peers.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::compat::ProtocolVersion;
use crate::profile::HashProfile;

#[cfg(feature = "openapi")]
use utoipa::ToSchema;

/// How a worker reads the video files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SourceAccess {
    /// Download the file with `GET /jobs/{id}/source`.
    Download,
    /// Read the file from a mount of the server's storage root, using the job's logical
    /// path below the worker's own mount point.
    SharedPath,
}

/// Information about the worker program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct WorkerInfo {
    /// Display name, e.g. the host name.
    pub name: String,
    /// Version of the worker program.
    pub version: String,
    /// Operating system and architecture, e.g. `macos-aarch64`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

/// The hashing implementation of the worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct HasherInfo {
    /// e.g. `video-hasher`.
    pub implementation: String,
    /// Full version, e.g. `0.1.4`.
    pub version: String,
    /// Ids of the hash profiles the worker can produce. Empty = any profile of its
    /// implementation and series; the worker then hashes with the parameters from the
    /// handshake response.
    #[serde(default)]
    pub profiles: Vec<String>,
}

/// What the worker can do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct Capabilities {
    /// Jobs the worker wants to run in parallel.
    pub max_concurrent: u32,
    /// Supported ways to read files, in order of preference.
    pub source_access: Vec<SourceAccess>,
    /// Hardware decoders in use, informational (e.g. `videotoolbox`).
    #[serde(default)]
    pub hwaccel: Vec<String>,
}

/// The worker keeps its name and parallel jobs in sync with the server (since 1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct SettingsSync {
    /// `revision` of the [`WorkerSettings`] the worker last received; `0` if none.
    pub revision: u64,
    /// The user changed name or parallel jobs on the worker since then: the server takes
    /// `worker.name` and `capabilities.max_concurrent` instead of sending its own values.
    #[serde(default)]
    pub changed: bool,
}

/// `POST /handshake`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct HandshakeRequest {
    #[cfg_attr(feature = "openapi", schema(value_type = String, example = "1.1"))]
    pub protocol_version: ProtocolVersion,
    pub worker: WorkerInfo,
    pub hasher: HasherInfo,
    pub capabilities: Capabilities,
    /// Present if the worker follows the settings of the server (since 1.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_sync: Option<SettingsSync>,
}

/// The worker's settings as stored on the server (since 1.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct WorkerSettings {
    /// Display name.
    pub name: String,
    /// Parallel jobs.
    pub max_concurrent: u32,
    /// 0–100, the worker's dispatch weight (informational for the worker).
    pub weight: u32,
    /// Raised on every change.
    pub revision: u64,
}

/// Successful handshake.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct HandshakeResponse {
    /// Send in the `vp-session` header from now on.
    pub session_id: String,
    /// Id of the worker this token belongs to.
    pub worker_id: String,
    /// Protocol version of the server.
    #[cfg_attr(feature = "openapi", schema(value_type = String, example = "1.0"))]
    pub protocol_version: ProtocolVersion,
    /// Version of the server program.
    pub server_version: String,
    /// The profile to hash with.
    pub profile: HashProfile,
    pub profile_id: String,
    /// The access mode chosen from the worker's list.
    pub source_access: SourceAccess,
    /// Concurrency granted by the server: the smaller of the worker's `max_concurrent` and
    /// the server's limit, or the server's limit for a worker with `settings_sync`.
    pub max_concurrent: u32,
    /// A lease lasts this long without a heartbeat.
    pub lease_seconds: u32,
    /// Send a heartbeat at least this often per running job.
    pub heartbeat_seconds: u32,
    /// The worker's settings on the server (since 1.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<WorkerSettings>,
}

/// `POST /jobs/lease`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct LeaseRequest {
    /// Upper bound of jobs to return (the server also respects the granted concurrency).
    pub max_jobs: u32,
    /// Long-poll: wait up to this many seconds for a job (capped at 30).
    pub wait_seconds: u32,
}

/// Where to read a job's video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct JobSource {
    /// Logical path below the storage root (for `shared_path`), `/`-separated.
    pub path: String,
    /// Download URL relative to the server origin (for `download`).
    pub download_url: String,
    /// File size in bytes, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// SHA-256 of the file (hex), if known; lets workers verify a download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// The video's original file name (not the name on disk), for display, logs and
    /// temporary files.
    pub file_name: String,
}

/// A leased job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct JobLease {
    pub job_id: i64,
    pub video_id: i64,
    /// Profile to hash with (same as in the handshake).
    pub profile_id: String,
    pub source: JobSource,
    /// Duration of the video in seconds, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    pub lease_expires_at: DateTime<Utc>,
}

/// Leased jobs; empty when the wait time passed without work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct LeaseResponse {
    pub jobs: Vec<JobLease>,
    /// The worker's current settings on the server (since 1.1). A syncing worker applies
    /// them when `revision` is newer than the one it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<WorkerSettings>,
}

/// `POST /jobs/{id}/heartbeat`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct HeartbeatRequest {
    pub frames_hashed: u64,
    /// 0–100, if the worker can estimate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct HeartbeatResponse {
    pub lease_expires_at: DateTime<Utc>,
    /// The worker's current settings on the server (since 1.1), as in [`LeaseResponse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<WorkerSettings>,
}

/// One sampled frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct FrameHash {
    pub frame_number: u64,
    pub timestamp_s: f64,
    /// PDQ quality 0–100.
    pub quality: u8,
    /// 256-bit PDQ hash as 64 hex digits.
    pub hash: String,
}

/// `POST /jobs/{id}/result`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct ResultRequest {
    /// Must equal the active profile id.
    pub profile_id: String,
    /// Exact hasher version used (informational).
    pub hasher_version: String,
    /// Frames in ascending time order.
    pub frames: Vec<FrameHash>,
    /// Wall-clock time spent hashing.
    pub elapsed_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct ResultResponse {
    /// `false` if the job had already been completed by another worker; the result was
    /// ignored but the call still succeeds.
    pub accepted: bool,
    pub frames_stored: u64,
}

/// `POST /jobs/{id}/fail`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct FailRequest {
    /// `true` for temporary problems (network, disk full on the worker); the job is
    /// retried, maybe by another worker. `false` when the video itself cannot be hashed.
    pub retryable: bool,
    pub message: String,
    /// Longer diagnostic text, e.g. an ffmpeg stderr excerpt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Machine-readable error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// 400: malformed request.
    BadRequest,
    /// 401: missing, unknown or revoked token.
    Unauthorized,
    /// 403: the worker is disabled on the server.
    WorkerDisabled,
    /// 404: unknown job.
    NotFound,
    /// 409: the worker cannot produce the active hash profile.
    ProfileMismatch,
    /// 409: the hasher version is outside the active profile's series.
    HasherVersionUnsupported,
    /// 409: the job is not leased by this worker (lease expired or job cancelled).
    LeaseLost,
    /// 410: the session is unknown (server restarted or settings changed); handshake again.
    SessionExpired,
    /// 422: the result is invalid (wrong profile, malformed hashes).
    InvalidResult,
    /// 426: protocol version not supported.
    ProtocolIncompatible,
    /// 500: server error.
    Internal,
}

impl ErrorCode {
    /// HTTP status code for this error.
    pub fn status(self) -> u16 {
        match self {
            ErrorCode::BadRequest => 400,
            ErrorCode::Unauthorized => 401,
            ErrorCode::WorkerDisabled => 403,
            ErrorCode::NotFound => 404,
            ErrorCode::ProfileMismatch
            | ErrorCode::HasherVersionUnsupported
            | ErrorCode::LeaseLost => 409,
            ErrorCode::SessionExpired => 410,
            ErrorCode::InvalidResult => 422,
            ErrorCode::ProtocolIncompatible => 426,
            ErrorCode::Internal => 500,
        }
    }
}

/// Body of every error response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(ToSchema))]
pub struct ErrorBody {
    pub error: ErrorCode,
    /// Human-readable explanation, suitable for showing to a user.
    pub message: String,
    /// Extra data, e.g. the supported protocol range or the active profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<Object>))]
    pub details: Option<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_fields_are_ignored() {
        let req: LeaseRequest =
            serde_json::from_str(r#"{"max_jobs": 2, "wait_seconds": 10, "future_field": true}"#)
                .unwrap();
        assert_eq!(req.max_jobs, 2);
    }

    #[test]
    fn error_codes_map_to_status() {
        assert_eq!(ErrorCode::ProtocolIncompatible.status(), 426);
        assert_eq!(ErrorCode::SessionExpired.status(), 410);
        let body = ErrorBody {
            error: ErrorCode::ProfileMismatch,
            message: "x".into(),
            details: None,
        };
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            serde_json::json!({"error": "profile_mismatch", "message": "x"})
        );
    }
}
