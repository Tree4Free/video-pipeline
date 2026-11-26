//! Hook für die Duplikat-Tabellen (`duplicates`, `duplicate_exceptions`) – Issue #91.

use rusqlite::Connection;
use vp_common::generated::Envelope;

use super::ProjectionError;

pub fn project(_tx: &Connection, _env: &Envelope) -> Result<(), ProjectionError> {
    Ok(())
}
