//! Hash Worker API, version 1.
//!
//! A hash worker is a process that computes vPDQ frame hashes for the server. It pulls jobs
//! over HTTPS, so it needs no inbound port and works behind NAT. The flow:
//!
//! 1. `POST /handshake`: the worker states its protocol version, hasher and capabilities;
//!    the server checks compatibility ([`compat`]) and answers with a session.
//! 2. `POST /jobs/lease`: long-poll for jobs.
//! 3. `GET /jobs/{id}/source` (or a shared mount): read the video.
//! 4. `POST /jobs/{id}/heartbeat` while hashing; it extends the lease.
//! 5. `POST /jobs/{id}/result` or `POST /jobs/{id}/fail`.
//! 6. `POST /session/close` on shutdown.
//!
//! All paths are relative to [`BASE_PATH`]. Every request carries the worker token as
//! `Authorization: Bearer <token>`; every request after the handshake also carries the
//! session id in the [`SESSION_HEADER`] header. The full description is in
//! `docs/hash-worker-protocol.md`; the OpenAPI document is generated from these types.

pub mod compat;
pub mod profile;
pub mod types;

#[cfg(feature = "hasher")]
pub mod hashing;
#[cfg(feature = "openapi")]
pub mod openapi;

pub use compat::{CompatError, PROTOCOL_VERSION, ProtocolVersion};
pub use profile::{HashProfile, Sampling};
pub use types::*;

/// Path prefix of all endpoints.
pub const BASE_PATH: &str = "/api/hash-worker/v1";

/// Header that carries the session id after the handshake.
pub const SESSION_HEADER: &str = "vp-session";

/// Endpoint paths relative to [`BASE_PATH`].
pub mod paths {
    pub const HANDSHAKE: &str = "/handshake";
    pub const SESSION_CLOSE: &str = "/session/close";
    pub const LEASE: &str = "/jobs/lease";
    /// `{id}` is the job id.
    pub const SOURCE: &str = "/jobs/{id}/source";
    pub const HEARTBEAT: &str = "/jobs/{id}/heartbeat";
    pub const RESULT: &str = "/jobs/{id}/result";
    pub const FAIL: &str = "/jobs/{id}/fail";

    /// Fills in the job id of a `{id}` path.
    pub fn job(path: &str, id: i64) -> String {
        path.replace("{id}", &id.to_string())
    }
}
