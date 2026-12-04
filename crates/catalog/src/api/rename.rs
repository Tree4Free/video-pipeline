//! `POST /videos/{video_id}/rename`: renames a stored library video (design doc 7.2).
//!
//! The catalog checks everything it knows from the DB synchronously (state, name rules,
//! collisions with other catalogued files); the sorter re-checks authoritatively against the
//! file system and answers with `vp.library.moved` or `vp.sort.failed`.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::post;
use serde::Deserialize;
use vp_common::generated::{LibraryRenameV1, LibraryRenameV1Title};
use vp_common::naming::check_file_stem;
use vp_common::paths::nfc;

use super::AppState;
use super::actions::{body, load_video, parse_id, user, video_ctx, video_id};
use super::commands::{Accepted, CommandContext, idempotent, send};
use super::error::ApiError;
use crate::db::videos::{self, VideoStatus};

pub fn routes() -> Router<AppState> {
    Router::new().route("/videos/{video_id}/rename", post(rename_video))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameRequest {
    title: String,
}

/// `(directory, stem, extension)` of a logical stored path; `None` without directory or
/// extension.
pub(super) fn split_stored(path: &str) -> Option<(&str, &str, &str)> {
    let (dir, file) = path.rsplit_once('/')?;
    let (stem, ext) = file.rsplit_once('.')?;
    if dir.is_empty() || stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some((dir, stem, ext))
}

/// NFC-normalizes `raw` and checks it strictly as a file stem (no sanitizing).
pub(super) fn check_title(raw: &str, ext: &str) -> Result<String, ApiError> {
    let t = nfc(raw);
    check_file_stem(&t, ext)
        .map_err(|e| ApiError::bad_request_code("invalid_name", e.to_string()))?;
    Ok(t)
}

async fn rename_video(
    State(state): State<AppState>,
    ctx: CommandContext,
    Path(id): Path<String>,
    b: Bytes,
) -> Result<Accepted, ApiError> {
    idempotent(&state, &ctx, &format!("rename:{id}"), || async {
        let id = parse_id(&id)?;
        let req: RenameRequest = body(&b)?;
        let corr = state
            .readers
            .read(move |conn| Ok(check_rename(conn, id, &req.title)))
            .await??;
        let vid = video_id(&corr.0)?;
        let cmd = LibraryRenameV1 {
            video_id: vid.clone(),
            title: corr.1,
            requested_by: user(&ctx)?,
        };
        Ok(send(&state, cmd, video_ctx(&vid)).await?.into())
    })
    .await
}

/// Returns the video's correlation id and the validated NFC title.
fn check_rename(
    conn: &rusqlite::Connection,
    id: i64,
    raw_title: &str,
) -> Result<(String, LibraryRenameV1Title), ApiError> {
    let v = load_video(conn, id)?;
    let not_in_library = |d: String| ApiError::conflict_code("not_in_library", d);
    if v.status != VideoStatus::Stored || v.replaced_by.is_some() {
        return Err(not_in_library(format!("video is {}, not STORED", v.status)));
    }
    let path = v
        .stored_path
        .as_deref()
        .ok_or_else(|| not_in_library("video has no stored file".into()))?;
    let (dir, stem, ext) = split_stored(path)
        .ok_or_else(|| not_in_library(format!("stored path {path:?} cannot be split")))?;
    let title = check_title(raw_title, ext)?;
    let typed = LibraryRenameV1Title::try_from(title.as_str())
        .map_err(|e| ApiError::bad_request_code("invalid_name", format!("title: {e}")))?;
    if title == stem {
        return Err(ApiError::conflict_code(
            "unchanged",
            "the new name equals the current name",
        ));
    }
    let wanted = format!("{title}.{ext}").to_lowercase();
    for (other, other_path) in videos::stored_paths_in_dir(conn, dir)? {
        let name = other_path.rsplit('/').next().unwrap_or(&other_path);
        if other != id && name.to_lowercase() == wanted {
            return Err(ApiError::conflict_code(
                "target_exists",
                format!("{other_path} already exists"),
            ));
        }
    }
    Ok((v.correlation_id, typed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_stored_variants() {
        assert_eq!(split_stored("lib/A/x.mp4"), Some(("lib/A", "x", "mp4")));
        assert_eq!(
            split_stored("lib/A/a.b.c.mkv"),
            Some(("lib/A", "a.b.c", "mkv"))
        );
        assert_eq!(split_stored("lib/A/noext"), None);
        assert_eq!(split_stored("x.mp4"), None);
    }
}
