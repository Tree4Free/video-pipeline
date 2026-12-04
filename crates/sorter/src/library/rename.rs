//! Umbenennen eines einsortierten Videos (`vp.library.rename`, Design-Doc 7.3).
//!
//! Ordner, Künstler und Endung bleiben; nur der Dateiname ändert sich. Der Name wird nie still
//! bereinigt und nie mit Suffix ` (2)` versehen: unzulässige Namen (`invalid_name`) und belegte
//! Ziele (`target_exists`) werden als `vp.sort.failed` abgelehnt. Die Verschiebung läuft über
//! [`move_video`] (Sort-Marker, ein `vp.library.moved` mit `reason: rename`) und ist damit
//! idempotent.

use vp_common::generated::{LibraryMovedV1Reason, LibraryRenameV1, SortFailedV1, Ulid};

use super::relocate::{MoveOutcome, MoveRequest, move_video};
use super::{
    EmitError, LibraryEnv, LibraryError, SortEmitter, SortEnvelope, SortEvent, failed_event_id,
};

/// Ausgang von [`rename`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameOutcome {
    /// Datei liegt unter dem neuen Namen (auch bei wiederholtem Aufruf).
    Renamed { path: String },
    /// Der Name ist schon der aktuelle: nichts verschoben, kein Event.
    Unchanged { path: String },
    /// Abgelehnt; `vp.sort.failed` wurde gesendet, nichts wurde verschoben.
    Rejected,
}

/// Benennt das Video um (siehe Moduldoku).
///
/// Dauerhafte Ablehnung ergibt `vp.sort.failed` (feste Event-ID aus der Command-ID) und
/// [`RenameOutcome::Rejected`]. Alles andere ist vorübergehend (`Err`): erneut aufrufen.
pub async fn rename<E: SortEmitter>(
    cmd_id: &Ulid,
    cmd: &LibraryRenameV1,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<RenameOutcome, LibraryError> {
    let title = vp_common::paths::nfc(&cmd.title);
    let req = MoveRequest {
        artist: None,
        title: Some(&title),
        reason: LibraryMovedV1Reason::Rename,
        strict: true,
    };
    let (code, detail) = match move_video(cmd_id, &cmd.video_id, &req, env, emitter).await? {
        MoveOutcome::Moved { path } => return Ok(RenameOutcome::Renamed { path }),
        MoveOutcome::Unchanged { path } => {
            tracing::info!(video_id = %cmd.video_id.0.as_str(), %path, "rename: name unchanged");
            return Ok(RenameOutcome::Unchanged { path });
        }
        MoveOutcome::NotInLibrary => (
            "not_in_library",
            "video has no file in the library".to_owned(),
        ),
        MoveOutcome::Refused { code, detail } => (code, detail),
    };
    tracing::warn!(video_id = %cmd.video_id.0.as_str(), error = code, %detail,
        "library.rename rejected");
    let event = SortFailedV1 {
        detail: Some(detail),
        error: code
            .try_into()
            .map_err(|e| EmitError(format!("invalid error code: {e}")))?,
        video_id: cmd.video_id.clone(),
    };
    emitter
        .emit(&SortEnvelope {
            id: failed_event_id(cmd_id).map_err(EmitError)?,
            causation_id: cmd_id.clone(),
            video_id: Some(cmd.video_id.clone()),
            event: SortEvent::Failed(event),
        })
        .await?;
    Ok(RenameOutcome::Rejected)
}
