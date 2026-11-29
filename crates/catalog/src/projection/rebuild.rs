//! Neuaufbau der Fachtabellen aus `events` (Design-Doc 8.1).

use rusqlite::Connection;

use super::{ProjectionError, envelope_from, project};
use crate::db::events::EventRecord;
use crate::naming::Naming;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebuildStats {
    pub events: u64,
    /// Events, die sich nicht projizieren ließen (ungültiger Umschlag).
    pub skipped: u64,
}

/// Fachtabellen in Löschreihenfolge (Fremdschlüssel). Tabellen aus Folge-Issues stehen
/// bereits hier; fehlen sie in einem alten Schema, werden sie übersprungen.
const TABLES: &[&str] = &[
    "trash",
    "sort_info",
    "artist_aliases",
    "artists",
    "duplicate_exceptions",
    "duplicates",
    "rejects",
    "vpdq_frames",
    "videos",
];

/// Leert die Fachtabellen und spielt alle gespeicherten Events in einer Transaktion neu ein.
///
/// Alias-Schlüssel werden nach den **aktuellen** Regeln in `naming` neu berechnet (konsistent
/// mit dem Sorter); nach einer Änderung der Match-Regeln erzeugt ein Neuaufbau also neue Schlüssel.
pub fn rebuild(conn: &mut Connection, naming: &Naming) -> Result<RebuildStats, ProjectionError> {
    let tx = conn.transaction()?;
    for t in TABLES {
        let exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [t],
            |r| r.get(0),
        )?;
        if exists {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
    }
    let records: Vec<EventRecord> = {
        let mut stmt = tx.prepare(
            "SELECT id, type, version, source, time, subject, correlation_id, causation_id, data
             FROM events ORDER BY time, id",
        )?;
        stmt.query_map([], |r| {
            Ok(EventRecord {
                id: r.get(0)?,
                r#type: r.get(1)?,
                version: r.get(2)?,
                source: r.get(3)?,
                time: r.get(4)?,
                subject: r.get(5)?,
                correlation_id: r.get(6)?,
                causation_id: r.get(7)?,
                data: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut stats = RebuildStats::default();
    for rec in &records {
        stats.events += 1;
        match envelope_from(rec) {
            Ok(env) => project(&tx, &env, naming)?,
            Err(e) => {
                tracing::warn!(event = %rec.id, error = %e, "cannot project stored event");
                stats.skipped += 1;
            }
        }
    }
    tx.commit()?;
    Ok(stats)
}
