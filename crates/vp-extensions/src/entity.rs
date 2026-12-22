//! Videos and artists as scripts see them.

use rusqlite::Connection;
use serde_json::{Value, json};
use vp_catalog::artists::{self, Artist};
use vp_catalog::external_data::{self, Entity};
use vp_catalog::videos::Video;
use vp_catalog::{DbError, videos};
use vp_core::VideoId;
use vp_core::ids::ArtistId;

use crate::manifest::Manifest;
use crate::schema;

/// Adds `external` (data of all extensions) and `data` (the running extension's own part).
fn with_data(
    conn: &Connection,
    entity: Entity,
    extension_id: &str,
    manifest: &Manifest,
    mut out: Value,
) -> Result<Value, DbError> {
    let external = external_data::all(conn, entity)?;
    let own = external
        .get(extension_id)
        .cloned()
        .unwrap_or_else(|| json!({}));
    out["data"] = match manifest.data_schema(entity.kind()) {
        Some(s) => schema::with_nulls(s, &own),
        None => own,
    };
    out["external"] = Value::Object(external);
    Ok(out)
}

pub fn artist(
    conn: &Connection,
    a: &Artist,
    extension_id: &str,
    manifest: &Manifest,
) -> Result<Value, DbError> {
    with_data(
        conn,
        Entity::Artist(a.id),
        extension_id,
        manifest,
        json!({"id": a.id, "name": a.name, "aliases": a.aliases}),
    )
}

pub fn video(
    conn: &Connection,
    v: &Video,
    extension_id: &str,
    manifest: &Manifest,
) -> Result<Value, DbError> {
    let artist = match v.artist_id {
        Some(id) => artist(conn, &artists::get(conn, id)?, extension_id, manifest)?,
        None => Value::Null,
    };
    with_data(
        conn,
        Entity::Video(v.id),
        extension_id,
        manifest,
        json!({
            "id": v.id,
            "status": v.status.as_str(),
            "origin": v.origin.as_str(),
            "original_name": v.original_name,
            "title": v.title,
            "artist": artist,
            "path": v.path.as_ref().map(|p| p.as_str()),
            "sha256": v.sha256,
            "size_bytes": v.size_bytes,
            "duration_s": v.probe.as_ref().map(|p| p.duration_s),
            "probe": v.probe,
            "created_at": v.created_at,
            "updated_at": v.updated_at,
        }),
    )
}

/// A video by id; `null` if it does not exist (any more).
pub fn find_video(
    conn: &Connection,
    id: VideoId,
    extension_id: &str,
    manifest: &Manifest,
) -> Result<Value, DbError> {
    match videos::find(conn, id)? {
        Some(v) => video(conn, &v, extension_id, manifest),
        None => Ok(Value::Null),
    }
}

/// An artist by id; `null` if it does not exist (any more).
pub fn find_artist(
    conn: &Connection,
    id: ArtistId,
    extension_id: &str,
    manifest: &Manifest,
) -> Result<Value, DbError> {
    match artists::get(conn, id) {
        Ok(a) => artist(conn, &a, extension_id, manifest),
        Err(DbError::NotFound(_)) => Ok(Value::Null),
        Err(e) => Err(e),
    }
}
