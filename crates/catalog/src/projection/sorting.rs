//! Hook für Sortierung, Künstler und Papierkorb (`sort_info`, `artists`, `trash`) – Issue #92.

use rusqlite::Connection;
use vp_common::generated::Envelope;

use super::ProjectionError;

pub fn project(_tx: &Connection, _env: &Envelope) -> Result<(), ProjectionError> {
    Ok(())
}
