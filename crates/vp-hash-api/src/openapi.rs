//! OpenAPI 3.1 document of the Hash Worker API (feature `openapi`).
//!
//! The document is generated from the types in this crate and checked in as
//! `docs/api/hash-worker-v1.yaml`; a test fails when the two drift apart. Regenerate with
//! `UPDATE_OPENAPI=1 cargo test -p vp-hash-api openapi`.

#![allow(dead_code)] // The path functions only carry documentation.

use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::profile::{HashProfile, Sampling};
use crate::types::*;

/// Handshake: check compatibility and open a session.
///
/// Checks, in this order: token (401), protocol version (426), worker enabled (403),
/// hash profile (409 `profile_mismatch`), hasher version (409 `hasher_version_unsupported`).
/// A new handshake replaces the worker's previous session; jobs leased in the old session
/// go back to the queue.
#[utoipa::path(
    post, path = "/handshake", tag = "session",
    request_body = HandshakeRequest,
    responses(
        (status = 200, description = "Session opened", body = HandshakeResponse),
        (status = 401, description = "Unknown or revoked token", body = ErrorBody),
        (status = 403, description = "Worker disabled", body = ErrorBody),
        (status = 409, description = "Profile or hasher version incompatible", body = ErrorBody),
        (status = 426, description = "Protocol version not supported", body = ErrorBody),
    ),
    security(("token" = []))
)]
fn handshake() {}

/// Close the session; running jobs go back to the queue immediately.
#[utoipa::path(
    post, path = "/session/close", tag = "session",
    responses((status = 204, description = "Closed")),
    security(("token" = [], "session" = []))
)]
fn session_close() {}

/// Lease jobs (long-poll).
///
/// Returns as soon as at least one job is available or after `wait_seconds` with an empty
/// list. The server hands new jobs to the enabled worker with the highest weight that has
/// a free slot; lower-weight workers get jobs when the preferred ones are busy.
#[utoipa::path(
    post, path = "/jobs/lease", tag = "jobs",
    request_body = LeaseRequest,
    responses(
        (status = 200, description = "Leased jobs, maybe none", body = LeaseResponse),
        (status = 410, description = "Session expired, handshake again", body = ErrorBody),
    ),
    security(("token" = [], "session" = []))
)]
fn lease() {}

/// Download the video of a leased job. Supports HTTP `Range` requests.
#[utoipa::path(
    get, path = "/jobs/{id}/source", tag = "jobs",
    params(("id" = i64, Path, description = "Job id")),
    responses(
        (status = 200, description = "The file", content_type = "application/octet-stream"),
        (status = 206, description = "Part of the file"),
        (status = 409, description = "Lease lost", body = ErrorBody),
    ),
    security(("token" = [], "session" = []))
)]
fn source() {}

/// Report progress and extend the lease.
#[utoipa::path(
    post, path = "/jobs/{id}/heartbeat", tag = "jobs",
    params(("id" = i64, Path, description = "Job id")),
    request_body = HeartbeatRequest,
    responses(
        (status = 200, description = "Lease extended", body = HeartbeatResponse),
        (status = 409, description = "Lease lost: stop working on the job", body = ErrorBody),
    ),
    security(("token" = [], "session" = []))
)]
fn heartbeat() {}

/// Deliver the frame hashes.
#[utoipa::path(
    post, path = "/jobs/{id}/result", tag = "jobs",
    params(("id" = i64, Path, description = "Job id")),
    request_body = ResultRequest,
    responses(
        (status = 200, description = "Stored, or ignored if already completed", body = ResultResponse),
        (status = 409, description = "Lease lost", body = ErrorBody),
        (status = 422, description = "Invalid result", body = ErrorBody),
    ),
    security(("token" = [], "session" = []))
)]
fn result() {}

/// Report that the job could not be completed.
#[utoipa::path(
    post, path = "/jobs/{id}/fail", tag = "jobs",
    params(("id" = i64, Path, description = "Job id")),
    request_body = FailRequest,
    responses(
        (status = 204, description = "Recorded"),
        (status = 409, description = "Lease lost", body = ErrorBody),
    ),
    security(("token" = [], "session" = []))
)]
fn fail() {}

struct Security;

impl Modify for Security {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "token",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some("Worker token created on the server"))
                    .build(),
            ),
        );
        components.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                crate::SESSION_HEADER,
                "Session id from the handshake",
            ))),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Video Pipeline Hash Worker API",
        version = "1.0",
        description = "Pull-based API for remote vPDQ hash workers. See docs/hash-worker-protocol.md."
    ),
    servers((url = "/api/hash-worker/v1")),
    paths(handshake, session_close, lease, source, heartbeat, result, fail),
    components(schemas(
        HashProfile, Sampling, SourceAccess, WorkerInfo, HasherInfo, Capabilities,
        HandshakeRequest, HandshakeResponse, SettingsSync, WorkerSettings, LeaseRequest, LeaseResponse, JobLease, JobSource,
        HeartbeatRequest, HeartbeatResponse, FrameHash, ResultRequest, ResultResponse,
        FailRequest, ErrorBody, ErrorCode
    )),
    modifiers(&Security),
    tags(
        (name = "session", description = "Handshake and session lifecycle"),
        (name = "jobs", description = "Leasing and completing hash jobs")
    )
)]
struct ApiDoc;

/// The OpenAPI document.
pub fn document() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}

/// The OpenAPI document as YAML.
pub fn yaml() -> String {
    document().to_yaml().expect("OpenAPI document serializes")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    #[test]
    fn checked_in_document_is_current() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/api/hash-worker-v1.yaml");
        let generated = super::yaml();
        if std::env::var_os("UPDATE_OPENAPI").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &generated).unwrap();
            return;
        }
        let checked_in = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            checked_in == generated,
            "docs/api/hash-worker-v1.yaml is out of date; run \
             `UPDATE_OPENAPI=1 cargo test -p vp-hash-api openapi`"
        );
    }
}
