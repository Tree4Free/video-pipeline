//! Sorter settings, stored in the catalog under the key `sorter`.

use rusqlite::Connection;
use vp_catalog::{DbError, settings};

pub use crate::naming::SorterConfig;

/// Settings key.
pub const KEY: &str = "sorter";

pub fn load(conn: &Connection) -> Result<SorterConfig, DbError> {
    settings::get_or_default(conn, KEY)
}

pub fn save(conn: &Connection, value: &SorterConfig) -> Result<(), DbError> {
    settings::set(conn, KEY, value)
}
