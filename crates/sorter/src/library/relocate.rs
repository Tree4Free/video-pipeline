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

use super::library_index::{by_artist, current, pending_move};
use super::marker::{MovePlan, MoveStage, SortMarker};
use super::reencode::finish_pending;
use super::{
    LibraryEnv, LibraryError, SortEmitter, SortEnvelope, SortEvent, conv, move_no_overwrite,
    new_ulid, save, ulid,
};
use crate::naming::{self, LIBRARY_EXTENSION, Outcome, fold, letter_group};

/// Ausgang von [`move_video`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    /// Datei liegt am neuen Ort (auch bei wiederholtem Aufruf).
    Moved { path: String },
    /// Zielpfad ist der aktuelle Pfad: nichts verschoben, kein Event.
    Unchanged { path: String },
    /// Video hat keine einsortierte Datei (kein Marker, noch in `_Unsortiert`, Datei fehlt).
    NotInLibrary,
}

/// Verschiebt die Datei des Videos zu `artist` (und optional neuem `title`).
///
/// `cause` ist die ID des auslösenden Events/Commands (Idempotenzschlüssel). Bei
/// [`LibraryMovedV1Reason::SortAssign`] wird ein unbekannter Künstler zuerst über
/// `vp.artist.added` (`source: manual`) aufgenommen. Fehler sind vorübergehend: erneut aufrufen.
pub async fn move_video<E: SortEmitter>(
    cause: &Ulid,
    video_id: &VideoId,
    artist: &str,
    title: Option<&str>,
    reason: LibraryMovedV1Reason,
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
        let path = finish(&mut marker, i, &dir, env, emitter).await?;
        return Ok(MoveOutcome::Moved { path });
    }
    // Unfertigen Tausch einer kodierten Fassung (7.6) und unfertige Verschiebung eines anderen
    // Auslösers zuerst abschließen.
    finish_pending(&mut marker, &dir, env, emitter).await?;
    if pending_move(&marker) {
        let i = marker.moves.len() - 1;
        finish(&mut marker, i, &dir, env, emitter).await?;
    }

    let Some(cur) = current(&marker) else {
        return Ok(MoveOutcome::NotInLibrary);
    };
    if !env.storage.to_physical(&cur.path)?.is_file() {
        tracing::warn!(video_id = %video_id.0.as_str(), path = %cur.path,
            "library file is missing; not moved");
        return Ok(MoveOutcome::NotInLibrary);
    }
    let plan = match plan(cause, &cur, artist, title, reason, env) {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(MoveOutcome::Unchanged { path: cur.path }),
        Err(detail) => return Err(LibraryError::Marker(detail)),
    };
    // Alle Werte müssen in die generierten Typen passen, sonst scheitert die Verschiebung
    // jetzt und nicht erst nach dem Verschieben.
    events(&plan, video_id, cause).map_err(LibraryError::Marker)?;
    marker.moves.push(plan);
    save(&marker, &dir)?;
    let i = marker.moves.len() - 1;
    let path = finish(&mut marker, i, &dir, env, emitter).await?;
    Ok(MoveOutcome::Moved { path })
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
            let out = move_video(cause, &video_id, target, None, reason, env, emitter).await?;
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

/// Plant die Verschiebung. `Ok(None)`: Ziel = aktueller Pfad. `Err` = unbrauchbare Werte.
fn plan(
    cause: &Ulid,
    cur: &super::library_index::LibraryEntry,
    artist: &str,
    title: Option<&str>,
    reason: LibraryMovedV1Reason,
    env: &LibraryEnv,
) -> Result<Option<MovePlan>, String> {
    let cfg = env.config.as_ref();
    let (artist, add_artist_match_key) = match env.artists.resolve(artist) {
        Some(known) => (known.to_owned(), None),
        None if reason == LibraryMovedV1Reason::SortAssign => {
            (artist.to_owned(), Some(fold(artist, cfg.matching)))
        }
        None => (artist.to_owned(), None),
    };
    let title = title.map_or_else(|| cur.title.clone(), str::to_owned);
    let ext = cur
        .path
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map_or(LIBRARY_EXTENSION, |(_, e)| e);
    let wanted = Outcome::Sorted {
        group: letter_group(&artist, cfg),
        artist: artist.clone(),
        title: title.clone(),
        rule: naming::Rule::Manual,
        new_artist: add_artist_match_key.is_some(),
    }
    .target_path_with_ext(cfg, ext);
    if wanted == cur.path && add_artist_match_key.is_none() {
        return Ok(None);
    }
    let to = super::free_target(&env.storage, &wanted).map_err(|e| e.to_string())?;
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
    }))
}

/// Setzt den Plan `marker.moves[i]` fort (verschieben, Events senden) und liefert den Zielpfad.
async fn finish<E: SortEmitter>(
    marker: &mut SortMarker,
    i: usize,
    dir: &std::path::Path,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<String, LibraryError> {
    let video_id = VideoId::from(ulid(&marker.video_id).map_err(LibraryError::Marker)?);
    let mut plan = marker.moves[i].clone();
    let cause = ulid(&plan.cause_event_id).map_err(LibraryError::Marker)?;
    // Ein unbrauchbarer Plan (nur durch Handarbeit möglich) wird nicht fortgesetzt.
    events(&plan, &video_id, &cause).map_err(LibraryError::Marker)?;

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
    Ok(plan.to)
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
                name: conv(plan.artist.as_str().try_into())?,
                source: ArtistSource::Manual,
            }),
        )?);
    }
    out.push(env(
        &plan.event_id,
        SortEvent::Moved(LibraryMovedV1 {
            artist: Some(conv(ArtistName::try_from(plan.artist.as_str()))?),
            from: conv(plan.from.as_str().try_into())?,
            reason: plan.reason,
            title: Some(conv(LibraryMovedV1Title::try_from(plan.title.as_str()))?),
            to: conv(plan.to.as_str().try_into())?,
            video_id: video_id.clone(),
        }),
    )?);
    Ok(out)
}
