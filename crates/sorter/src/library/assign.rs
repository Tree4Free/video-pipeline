//! Manuelle Zuordnung eines Videos aus `_Unsortiert` (`vp.sort.assign`, Design-Doc 7.3).
//! Without `artist` the video is filed into `no_artist_dir` (rule `no_artist`).
//!
//! Der Plan (Zielpfad, Event-IDs) steht im Marker `staging/<id>/sort.json` (`assign`). Ein
//! doppelt zugestelltes Command setzt dort fort: verschoben wird höchstens einmal, Events
//! werden mit denselben IDs gesendet. Bereits einsortierte Dateien: [`super::relocate`].

use vp_common::generated::{
    ArtistAddedV1, ArtistSource, LibraryMovedV1Reason, SortAssignV1, SortCompletedV1, SortFailedV1,
    SortRule, Ulid, VideoId,
};

use super::collision::strict_conflict;
use super::marker::{AssignPlan, AssignStage, SortMarker, SortResult, Stage};
use super::reencode::finish_pending;
use super::relocate::{MoveOutcome, MoveRequest, move_video};
use super::{
    EmitError, LibraryEnv, LibraryError, SortEmitter, SortEnvelope, SortEvent, StrictMove, conv,
    failed_event_id, move_no_overwrite, move_strict, new_ulid, save, ulid,
};
use crate::naming::{self, LIBRARY_EXTENSION, Outcome, fold, letter_group};
use vp_common::naming::check_file_stem;
use vp_common::paths::nfc;

/// Ausgang von [`assign`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignOutcome {
    /// Datei liegt am neuen Ort (auch bei wiederholtem Aufruf).
    Assigned { path: String },
    /// Abgelehnt; `vp.sort.failed` wurde gesendet, nichts wurde verschoben.
    Rejected,
}

/// Ordnet ein Video aus `_Unsortiert` einem Künstler zu (siehe Moduldoku).
///
/// Dauerhafte Ablehnung (Video nicht in `_Unsortiert`, schon durch ein anderes Command
/// zugeordnet) ergibt `vp.sort.failed` und [`AssignOutcome::Rejected`]. Alles andere ist
/// vorübergehend (`Err`): erneut aufrufen, der Marker setzt fort.
pub async fn assign<E: SortEmitter>(
    cmd_id: &Ulid,
    cmd: &SortAssignV1,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<AssignOutcome, LibraryError> {
    let video_id = cmd.video_id.clone();
    let staging_dir = env
        .storage
        .to_physical(&format!("staging/{}", video_id.0.as_str()))?;
    let Some(mut marker) =
        SortMarker::load(&staging_dir).map_err(|e| LibraryError::Marker(e.to_string()))?
    else {
        return reject(
            cmd_id,
            &video_id,
            emitter,
            "not_unorganized",
            "no sort marker",
        )
        .await;
    };

    // Unfertigen Tausch einer kodierten Fassung (7.6) zuerst abschließen: danach stimmt der Pfad.
    finish_pending(&mut marker, &staging_dir, env, emitter).await?;

    // Bereits einsortierte Bibliotheksdatei: neu zuordnen (Verschiebung + `vp.library.moved`).
    if marker.assign.is_none() && matches!(marker.result, SortResult::Sorted { .. }) {
        let title = cmd.title.as_ref().map(|t| t.to_string());
        let Some(artist) = cmd.artist.as_ref().map(|a| a.to_string()) else {
            return reject(
                cmd_id,
                &video_id,
                emitter,
                "assign_failed",
                "a video filed under an artist cannot be filed without one",
            )
            .await;
        };
        let req = MoveRequest {
            artist: Some(&artist),
            title: title.as_deref(),
            reason: LibraryMovedV1Reason::SortAssign,
            strict: cmd.strict_name,
        };
        let out = move_video(cmd_id, &video_id, &req, env, emitter).await?;
        return match out {
            MoveOutcome::Moved { path } | MoveOutcome::Unchanged { path } => {
                Ok(AssignOutcome::Assigned { path })
            }
            MoveOutcome::Refused { code, detail } => {
                reject(cmd_id, &video_id, emitter, code, &detail).await
            }
            MoveOutcome::NotInLibrary => {
                reject(
                    cmd_id,
                    &video_id,
                    emitter,
                    "not_unorganized",
                    "library file is missing",
                )
                .await
            }
        };
    }

    if marker.assign.is_none() {
        let in_unorganized = marker.stage == Stage::Done
            && matches!(marker.result, SortResult::Unorganized { .. })
            && env.storage.to_physical(&marker.target)?.is_file();
        if !in_unorganized {
            return reject(
                cmd_id,
                &video_id,
                emitter,
                "not_unorganized",
                "video is not in the unorganized folder",
            )
            .await;
        }
        match plan(cmd_id, cmd, env, &marker) {
            Ok(p) => {
                marker.assign = Some(p);
                save(&marker, &staging_dir)?;
            }
            Err((code, detail)) => {
                return reject(cmd_id, &video_id, emitter, code, &detail).await;
            }
        }
    }
    let mut plan = marker.assign.take().expect("plan was set above");
    if plan.command_id != cmd_id.as_str() {
        return reject(
            cmd_id,
            &video_id,
            emitter,
            "already_assigned",
            "video was assigned by another command",
        )
        .await;
    }
    // Ein unbrauchbarer Plan (nur durch Handarbeit möglich) wird nicht fortgesetzt.
    events(&plan, &video_id, cmd_id).map_err(LibraryError::Marker)?;

    if plan.stage < AssignStage::Moved && plan.strict {
        match move_strict(&env.storage, &plan.from, &plan.to)? {
            StrictMove::Moved | StrictMove::AlreadyDone => {}
            StrictMove::TargetTaken(taken) => {
                // Nothing was moved or sent: drop the plan so a retry can plan afresh.
                save(&marker, &staging_dir)?;
                return reject(cmd_id, &video_id, emitter, "target_exists", &taken).await;
            }
            StrictMove::SourceMissing => {
                return Err(LibraryError::io(
                    format!("unorganized file {}", plan.from),
                    std::io::Error::from(std::io::ErrorKind::NotFound),
                ));
            }
        }
        plan.stage = AssignStage::Moved;
        marker.assign = Some(plan.clone());
        save(&marker, &staging_dir)?;
    }
    if plan.stage < AssignStage::Moved {
        let (from, mut to) = (plan.from.clone(), plan.to.clone());
        move_no_overwrite(&env.storage, &from, &mut to)?.ok_or_else(|| {
            LibraryError::io(
                format!("unorganized file {from}"),
                std::io::Error::from(std::io::ErrorKind::NotFound),
            )
        })?;
        plan.to = to;
        plan.stage = AssignStage::Moved;
        marker.assign = Some(plan.clone());
        save(&marker, &staging_dir)?;
    }
    if plan.stage < AssignStage::Done {
        let evs = events(&plan, &video_id, cmd_id).map_err(LibraryError::Marker)?;
        for (i, ev) in evs.iter().enumerate().skip(plan.emitted) {
            emitter.emit(ev).await?;
            plan.emitted = i + 1;
            marker.assign = Some(plan.clone());
            save(&marker, &staging_dir)?;
        }
        plan.stage = AssignStage::Done;
        marker.assign = Some(plan.clone());
        save(&marker, &staging_dir)?;
    }
    Ok(AssignOutcome::Assigned { path: plan.to })
}

/// Plant die Zuordnung. `Err` = dauerhafter Fehler (Code und Text für `vp.sort.failed`).
fn plan(
    cmd_id: &Ulid,
    cmd: &SortAssignV1,
    env: &LibraryEnv,
    marker: &SortMarker,
) -> Result<AssignPlan, (&'static str, String)> {
    let cfg = env.config.as_ref();
    let strict = cmd.strict_name;
    let failed = |detail: String| ("assign_failed", detail);
    let SortResult::Unorganized { title: old_title } = &marker.result else {
        return Err(failed("video is not unorganized".into()));
    };
    let title = cmd
        .title
        .as_ref()
        .map_or_else(|| old_title.clone(), |t| t.to_string());
    let title = if strict { nfc(&title) } else { title };
    // `None`: file without an artist (rule `no_artist`).
    let (artist, add_artist_match_key) = match cmd.artist.as_ref().map(|a| a.to_string()) {
        None => (None, None),
        Some(requested) => match env.artists.resolve(&requested) {
            Some(known) => (Some(known.to_owned()), None),
            None => {
                let key = fold(&requested, cfg.matching);
                (Some(requested), Some(key))
            }
        },
    };
    let ext = marker
        .target
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map_or(LIBRARY_EXTENSION, |(_, e)| e);
    if strict && let Err(e) = check_file_stem(&title, ext) {
        return Err(("invalid_name", e.to_string()));
    }
    let wanted = match &artist {
        Some(artist) => Outcome::Sorted {
            group: letter_group(artist, cfg),
            artist: artist.clone(),
            title: title.clone(),
            rule: naming::Rule::Manual,
            new_artist: add_artist_match_key.is_some(),
        }
        .target_path_with_ext(cfg, ext),
        None => naming::no_artist_path(cfg, &title, ext),
    };
    let to = if strict {
        if !wanted.ends_with(&format!("/{title}.{ext}")) {
            // Safety net: the sanitizer would have changed the name.
            return Err(("invalid_name", "name would be altered by sanitizing".into()));
        }
        match strict_conflict(&env.storage, &marker.target, &wanted) {
            Ok(None) => wanted,
            Ok(Some(taken)) => return Err(("target_exists", taken)),
            Err(e) => return Err(failed(e.to_string())),
        }
    } else {
        super::free_target(&env.storage, &wanted).map_err(|e| failed(e.to_string()))?
    };

    let plan = AssignPlan {
        command_id: cmd_id.to_string(),
        from: marker.target.clone(),
        to,
        artist,
        title,
        add_artist_match_key,
        artist_event_id: new_ulid(),
        sort_event_id: new_ulid(),
        stage: AssignStage::Planned,
        emitted: 0,
        strict,
    };
    // Alle Werte müssen in die generierten Typen passen, sonst scheitert die Zuordnung jetzt
    // und nicht erst nach dem Verschieben.
    events(&plan, &cmd.video_id, cmd_id).map_err(failed)?;
    Ok(plan)
}

/// Events der Zuordnung in Sendereihenfolge (Künstler zuerst), mit festen IDs.
fn events(
    plan: &AssignPlan,
    video_id: &VideoId,
    cmd_id: &Ulid,
) -> Result<Vec<SortEnvelope>, String> {
    let env = |id: &str, event| -> Result<SortEnvelope, String> {
        Ok(SortEnvelope {
            id: ulid(id)?,
            causation_id: cmd_id.clone(),
            video_id: Some(video_id.clone()),
            event,
        })
    };
    let mut out = Vec::new();
    if let Some(key) = &plan.add_artist_match_key {
        out.push(env(
            &plan.artist_event_id,
            SortEvent::ArtistAdded(ArtistAddedV1 {
                aliases: None,
                match_key: conv(key.as_str().try_into())?,
                name: conv(
                    plan.artist
                        .as_deref()
                        .ok_or("new artist without a name")?
                        .try_into(),
                )?,
                source: ArtistSource::Manual,
            }),
        )?);
    }
    out.push(env(
        &plan.sort_event_id,
        SortEvent::Completed(SortCompletedV1 {
            artist: plan
                .artist
                .as_deref()
                .map(|a| conv(a.try_into()))
                .transpose()?,
            path: conv(plan.to.as_str().try_into())?,
            remuxed: None,
            replaced_video_id: None,
            result: None,
            rule: if plan.artist.is_some() {
                SortRule::Manual
            } else {
                SortRule::NoArtist
            },
            sha256: None,
            title: conv(plan.title.as_str().try_into())?,
            video_id: video_id.clone(),
            warnings: vec![],
        }),
    )?);
    Ok(out)
}

async fn reject<E: SortEmitter>(
    cmd_id: &Ulid,
    video_id: &VideoId,
    emitter: &E,
    error: &str,
    detail: &str,
) -> Result<AssignOutcome, LibraryError> {
    tracing::warn!(video_id = %video_id.0.as_str(), error, detail, "sort.assign rejected");
    let event = SortFailedV1 {
        detail: Some(detail.to_owned()),
        error: error
            .try_into()
            .map_err(|e| EmitError(format!("invalid error code: {e}")))?,
        video_id: video_id.clone(),
    };
    // The strict-name refusals get a fixed ID (redelivery republishes the same event).
    let id = if matches!(error, "invalid_name" | "target_exists") {
        failed_event_id(cmd_id).map_err(EmitError)?
    } else {
        ulid(&new_ulid()).map_err(EmitError)?
    };
    emitter
        .emit(&SortEnvelope {
            id,
            causation_id: cmd_id.clone(),
            video_id: Some(video_id.clone()),
            event: SortEvent::Failed(event),
        })
        .await?;
    Ok(AssignOutcome::Rejected)
}
