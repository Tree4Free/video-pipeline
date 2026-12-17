//! Hashing settings, stored in the catalog under the key `hasher`.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use vp_catalog::{DbError, settings};
use vp_hash_api::HashProfile;

/// Settings key.
pub const KEY: &str = "hasher";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HashSettings {
    /// The active profile. Changing it requires re-hashing the library.
    pub profile: HashProfile,
    /// A lease lasts this long without a heartbeat.
    pub lease_seconds: u32,
    /// Workers send heartbeats at least this often.
    pub heartbeat_seconds: u32,
    /// A ready job that the preferred workers did not take within this time may go to any
    /// worker.
    pub yield_seconds: u32,
    /// Consecutive frames whose hashes differ by less than this Hamming distance are not
    /// stored (thinning of static scenes). `0` keeps every frame.
    pub frame_dedupe_distance: u32,
    /// Attempts per hash job before the video is rejected.
    pub max_attempts: u32,
    /// Seconds before a failed job is retried.
    pub retry_backoff_seconds: u32,
}

impl Default for HashSettings {
    fn default() -> Self {
        Self {
            profile: HashProfile::default(),
            lease_seconds: 120,
            heartbeat_seconds: 30,
            yield_seconds: 10,
            frame_dedupe_distance: 10,
            max_attempts: 3,
            retry_backoff_seconds: 60,
        }
    }
}

pub fn load(conn: &Connection) -> Result<HashSettings, DbError> {
    settings::get_or_default(conn, KEY)
}

pub fn save(conn: &Connection, value: &HashSettings) -> Result<(), DbError> {
    settings::set(conn, KEY, value)
}
