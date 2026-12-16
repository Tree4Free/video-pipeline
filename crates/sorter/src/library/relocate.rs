//! Verschieben einsortierter Bibliotheksdateien (Design-Doc 7.3): Künstler umbenennen oder
//! zusammenführen (`vp.artist.renamed`/`merged`) und bereits einsortierte Videos einem anderen
//! Künstler zuordnen (`vp.sort.assign`).
//!
//! Jede Dateiverschiebung ergibt genau ein `vp.library.moved`. Der Plan (Zielpfad, Event-IDs)
//! steht als [`MovePlan`] im Marker `staging/<id>/sort.json`; eine erneute Zustellung setzt dort
//! fort: höchstens einmal verschoben, Events mit denselben IDs. Es wird nie überschrieben oder
//! gelöscht; leere alte Ordner bleiben.

use vp_common::generated::{
    ArtistAddedV1, ArtistName, ArtistSource, LibraryMovedV1, LibraryMovedV1Reason,
    LibraryMovedV1Title, Ulid, VideoId,
};

use super::collision::{resolve_on_disk, strict_conflict};
use super::library_index::{by_artist, current, pending_move};
use super::marker::{MovePlan, MoveStage, SortMarker};
use super::reencode::finish_pending;
use super::{
    LibraryEnv, LibraryError, SortEmitter, SortEnvelope, SortEvent, StrictMove, conv,
    move_no_overwrite, move_strict, new_ulid, save, ulid,
};
use crate::naming::{self, LIBRARY_EXTENSION, Outcome, fold, letter_group};
use vp_common::naming::check_file_stem;
use vp_common::paths::nfc;

/// Ausgang von [`move_video`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    /// Datei liegt am neuen Ort (auch bei wiederholtem Aufruf).
    Moved { path: String },
    /// Zielpfad ist der aktuelle Pfad: nichts verschoben, kein Event.
    Unchanged { path: String },
    /// Video hat keine einsortierte Datei (kein Marker, noch in `_Unsortiert`, Datei fehlt).
    NotInLibrary,
    /// Dauerhaft abgelehnt (nur strikte Anfragen): `code` ist `invalid_name`, `target_exists`
    /// oder `not_in_library`. Nichts wurde verschoben, der Marker hat keinen offenen Plan.
    Refused { code: &'static str, detail: String },
}

/// Was [`move_video`] verschieben soll.
#[derive(Debug, Clone, Copy)]
pub struct MoveRequest<'a> {
    /// Neuer Künstler; `None` = Ordner und Künstler bleiben (Umbenennen).
    pub artist: Option<&'a str>,
    /// Neuer Titel; `None` = bisherigen behalten.
    pub title: Option<&'a str>,
    pub reason: LibraryMovedV1Reason,
    /// Zielname exakt (NFC, strenge Prüfung, nie ein Suffix ` (2)`): bei Verstoß
    /// [`MoveOutcome::Refused`].
    pub strict: bool,
}

/// Verschiebt die Datei des Videos gemäß `req` (Künstler und/oder Titel).
///
/// `cause` ist die ID des auslösenden Events/Commands (Idempotenzschlüssel). Bei
/// [`LibraryMovedV1Reason::SortAssign`] wird ein unbekannter Künstler zuerst über
/// `vp.artist.added` (`source: manual`) aufgenommen. Fehler sind vorübergehend: erneut aufrufen.
pub async fn move_video<E: SortEmitter>(
    cause: &Ulid,
    video_id: &VideoId,
    req: &MoveRequest<'_>,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<MoveOutcome, LibraryError> {
    let dir = env
        .storage
        .to_physical(&format!("staging/{}", video_id.0.as_str()))?;
    let Some(mut marker) =
        SortMarker::load(&dir).map_err(|e| LibraryError::Marker(e.to_string()))?
    else {
        return Ok(MoveOutcome::NotInLibrary);
    };

    if let Some(i) = marker
        .moves
        .iter()
        .position(|p| p.cause_event_id == cause.as_str())
    {
        return Ok(match finish(&mut marker, i, &dir, env, emitter).await? {
            Finish::Done(path) => MoveOutcome::Moved { path },
            Finish::Refused { code, detail } => MoveOutcome::Refused { code, detail },
        });
    }
    // Unfertigen Tausch einer kodierten Fassung (7.6) und unfertige Verschiebung eines anderen
    // Auslösers zuerst abschließen.
    finish_pending(&mut marker, &dir, env, emitter).await?;
    if pending_move(&marker) {
        let i = marker.moves.len() - 1;
        // Eine verworfene fremde Verschiebung ist ihr eigener Auslöser zu melden.
        finish(&mut marker, i, &dir, env, emitter).await?;
    }

    let Some(cur) = current(&marker) else {
        return Ok(MoveOutcome::NotInLibrary);
    };
    if !resolve_on_disk(&env.storage, &cur.path)?.is_some_and(|p| p.is_file()) {
        tracing::warn!(video_id = %video_id.0.as_str(), path = %cur.path,
            "library file is missing; not moved");
        return Ok(MoveOutcome::NotInLibrary);
    }
    let plan = match plan(cause, &cur, req, env) {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(MoveOutcome::Unchanged { path: cur.path }),
        Err(PlanError::Refused { code, detail }) => {
            return Ok(MoveOutcome::Refused { code, detail });
        }
        Err(PlanError::Invalid(detail)) => return Err(LibraryError::Marker(detail)),
    };
    // Alle Werte müssen in die generierten Typen passen, sonst scheitert die Verschiebung
    // jetzt und nicht erst nach dem Verschieben.
    events(&plan, video_id, cause).map_err(LibraryError::Marker)?;
    marker.moves.push(plan);
    save(&marker, &dir)?;
    let i = marker.moves.len() - 1;
    Ok(match finish(&mut marker, i, &dir, env, emitter).await? {
        Finish::Done(path) => MoveOutcome::Moved { path },
        Finish::Refused { code, detail } => MoveOutcome::Refused { code, detail },
    })
}

/// Verschiebt alle Dateien der Künstler `sources` zu `target` (Umbenennen/Zusammenführen).
/// Liefert die Anzahl der Dateien, die in diesem Aufruf verschoben bzw. fortgesetzt wurden.
pub async fn move_artist<E: SortEmitter>(
    cause: &Ulid,
    sources: &[String],
    target: &str,
    reason: LibraryMovedV1Reason,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<usize, LibraryError> {
    let mut moved = 0;
    for src in sources.iter().filter(|s| s.as_str() != target) {
        for entry in by_artist(&env.storage, src)? {
            let video_id = VideoId::from(ulid(&entry.video_id).map_err(LibraryError::Marker)?);
            let req = MoveRequest {
                artist: Some(target),
                title: None,
                reason,
                strict: false,
            };
            let out = move_video(cause, &video_id, &req, env, emitter).await?;
            if matches!(out, MoveOutcome::Moved { .. }) {
                moved += 1;
            }
        }
        warn_leftovers(env, src);
    }
    Ok(moved)
}

/// Warnt, wenn im alten Künstlerordner noch Dateien liegen (z. B. ohne Marker importiert).
fn warn_leftovers(env: &LibraryEnv, old_artist: &str) {
    let cfg = env.config.as_ref();
    let file = Outcome::Sorted {
        group: letter_group(old_artist, cfg),
        artist: old_artist.to_owned(),
        title: "x".into(),
        rule: naming::Rule::Manual,
        new_artist: false,
    }
    .target_path(cfg);
    let Some((dir, _)) = file.rsplit_once('/') else {
        return;
    };
    let Ok(phys) = env.storage.to_physical(dir) else {
        return;
    };
    let left = std::fs::read_dir(phys)
        .map(|d| d.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0);
    if left > 0 {
        tracing::warn!(
            folder = dir,
            files = left,
            "old artist folder still contains files without a sort marker; not moved"
        );
    }
}

/// Fehler von [`plan`].
enum PlanError {
    /// Dauerhaft abgelehnt (strikte Anfrage).
    Refused { code: &'static str, detail: String },
    /// Unbrauchbare Werte oder Platten-Fehler (vorübergehend, wie bisher).
    Invalid(String),
}

impl From<LibraryError> for PlanError {
    fn from(e: LibraryError) -> Self {
        Self::Invalid(e.to_string())
    }
}

/// Plant die Verschiebung. `Ok(None)`: Ziel = aktueller Pfad.
fn plan(
    cause: &Ulid,
    cur: &super::library_index::LibraryEntry,
    req: &MoveRequest<'_>,
    env: &LibraryEnv,
) -> Result<Option<MovePlan>, PlanError> {
    let cfg = env.config.as_ref();
    let strict = req.strict;
    let reason = req.reason;
    let ext = cur
        .path
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map_or(LIBRARY_EXTENSION, |(_, e)| e);
    let title = req.title.map_or_else(
        || cur.title.clone(),
        |t| if strict { nfc(t) } else { t.to_owned() },
    );
    if strict && let Err(e) = check_file_stem(&title, ext) {
        return Err(PlanError::Refused {
            code: "invalid_name",
            detail: e.to_string(),
        });
    }
    let (artist, add_artist_match_key, wanted) = match req.artist {
        // Umbenennen: Ordner und Künstler bleiben, auch wenn die Künstlerliste den Namen
        // inzwischen anders auflöst.
        None => {
            let dir = cur.path.rsplit_once('/').map_or("", |(d, _)| d);
            let file = format!("{title}.{ext}");
            let wanted = if dir.is_empty() {
                file
            } else {
                format!("{dir}/{file}")
            };
            (cur.artist.clone(), None, wanted)
        }
        Some(artist) => {
            let (artist, key) = match env.artists.resolve(artist) {
                Some(known) => (known.to_owned(), None),
                None if reason == LibraryMovedV1Reason::SortAssign => {
                    (artist.to_owned(), Some(fold(artist, cfg.matching)))
                }
                None => (artist.to_owned(), None),
            };
            let wanted = Outcome::Sorted {
                group: letter_group(&artist, cfg),
                artist: artist.clone(),
                title: title.clone(),
                rule: naming::Rule::Manual,
                new_artist: key.is_some(),
            }
            .target_path_with_ext(cfg, ext);
            (Some(artist), key, wanted)
        }
    };
    if strict && !wanted.ends_with(&format!("/{title}.{ext}")) {
        // Safety net: the sanitizer would have changed the name.
        return Err(PlanError::Refused {
            code: "invalid_name",
            detail: "name would be altered by sanitizing".into(),
        });
    }
    if wanted == cur.path && add_artist_match_key.is_none() {
        return Ok(None);
    }
    let to = if strict {
        if let Some(taken) = strict_conflict(&env.storage, &cur.path, &wanted)? {
            return Err(PlanError::Refused {
                code: "target_exists",
                detail: taken,
            });
        }
        wanted
    } else {
        super::free_target(&env.storage, &wanted)?
    };
    Ok(Some(MovePlan {
        cause_event_id: cause.to_string(),
        reason,
        from: cur.path.clone(),
        to,
        artist,
        title,
        add_artist_match_key,
        artist_event_id: new_ulid(),
        event_id: new_ulid(),
        stage: MoveStage::Planned,
        emitted: 0,
        strict,
    }))
}

/// Ausgang von [`finish`].
enum Finish {
    Done(String),
    /// Strenger Plan verworfen, bevor etwas verschoben oder gesendet wurde.
    Refused {
        code: &'static str,
        detail: String,
    },
}

/// Setzt den Plan `marker.moves[i]` fort (verschieben, Events senden) und liefert den Zielpfad.
async fn finish<E: SortEmitter>(
    marker: &mut SortMarker,
    i: usize,
    dir: &std::path::Path,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<Finish, LibraryError> {
    let video_id = VideoId::from(ulid(&marker.video_id).map_err(LibraryError::Marker)?);
    let mut plan = marker.moves[i].clone();
    let cause = ulid(&plan.cause_event_id).map_err(LibraryError::Marker)?;
    // Ein unbrauchbarer Plan (nur durch Handarbeit möglich) wird nicht fortgesetzt.
    events(&plan, &video_id, &cause).map_err(LibraryError::Marker)?;

    if plan.stage < MoveStage::Moved && plan.strict {
        // Strikter Plan (Stufe `Planned`: nichts verschoben, nichts gesendet).
        match move_strict(&env.storage, &plan.from, &plan.to)? {
            StrictMove::Moved | StrictMove::AlreadyDone => {}
            StrictMove::TargetTaken(taken) => {
                marker.moves.remove(i);
                save(marker, dir)?;
                return Ok(Finish::Refused {
                    code: "target_exists",
                    detail: taken,
                });
            }
            StrictMove::SourceMissing => {
                marker.moves.remove(i);
                save(marker, dir)?;
                return Ok(Finish::Refused {
                    code: "not_in_library",
                    detail: format!("library file {} is missing", plan.from),
                });
            }
        }
        plan.stage = MoveStage::Moved;
        marker.moves[i] = plan.clone();
        save(marker, dir)?;
    }
    if plan.stage < MoveStage::Moved {
        let (from, mut to) = (plan.from.clone(), plan.to.clone());
        move_no_overwrite(&env.storage, &from, &mut to)?.ok_or_else(|| {
            LibraryError::io(
                format!("library file {from}"),
                std::io::Error::from(std::io::ErrorKind::NotFound),
            )
        })?;
        plan.to = to;
        plan.stage = MoveStage::Moved;
        marker.moves[i] = plan.clone();
        save(marker, dir)?;
    }
    if plan.stage < MoveStage::Done {
        let evs = events(&plan, &video_id, &cause).map_err(LibraryError::Marker)?;
        for (k, ev) in evs.iter().enumerate().skip(plan.emitted) {
            emitter.emit(ev).await?;
            plan.emitted = k + 1;
            marker.moves[i] = plan.clone();
            save(marker, dir)?;
        }
        plan.stage = MoveStage::Done;
        marker.moves[i] = plan.clone();
        save(marker, dir)?;
    }
    Ok(Finish::Done(plan.to))
}

/// Events der Verschiebung in Sendereihenfolge (Künstler zuerst), mit festen IDs.
fn events(plan: &MovePlan, video_id: &VideoId, cause: &Ulid) -> Result<Vec<SortEnvelope>, String> {
    let env = |id: &str, event| -> Result<SortEnvelope, String> {
        Ok(SortEnvelope {
            id: ulid(id)?,
            causation_id: cause.clone(),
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
        &plan.event_id,
        SortEvent::Moved(LibraryMovedV1 {
            artist: plan
                .artist
                .as_deref()
                .map(|a| conv(ArtistName::try_from(a)))
                .transpose()?,
            from: conv(plan.from.as_str().try_into())?,
            reason: plan.reason,
            title: Some(conv(LibraryMovedV1Title::try_from(plan.title.as_str()))?),
            to: conv(plan.to.as_str().try_into())?,
            video_id: video_id.clone(),
        }),
    )?);
    Ok(out)
}
