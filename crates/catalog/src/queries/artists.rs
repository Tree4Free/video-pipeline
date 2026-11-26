//! `vp.catalog.artists.list`: aktuelle Künstlerliste mit Aliassen.

use rusqlite::Connection;
use serde_json::json;
use vp_common::generated::{CatalogArtistsListRequestV1, CatalogArtistsListResponseV1};

use super::QueryError;
use crate::db::artists;

pub fn artists_list(
    conn: &Connection,
    _req: &CatalogArtistsListRequestV1,
) -> Result<CatalogArtistsListResponseV1, QueryError> {
    let internal = |e: crate::db::DbError| QueryError::Internal(e.to_string());
    let mut items = Vec::new();
    for a in artists::list(conn).map_err(internal)? {
        let aliases = artists::aliases(conn, a.id).map_err(internal)?;
        items.push(json!({
            "id": a.id, "name": a.name, "match_key": a.match_key,
            "source": a.source, "aliases": aliases,
        }));
    }
    serde_json::from_value(json!({
        "artists": items,
        "generated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }))
    .map_err(|e| QueryError::Internal(e.to_string()))
}
