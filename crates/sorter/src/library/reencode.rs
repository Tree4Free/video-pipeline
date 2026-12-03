//! Kodierte Fassung einsetzen oder verwerfen (Design-Doc 7.6, ab v0.7).
//!
//! [`apply_reencode`] verarbeitet ein `vp.verify.completed` mit `source_sha256`: Die kodierte
//! Datei liegt in `staging/<id>/`, die Bibliotheksdatei, aus der kodiert wurde, am aktuellen
//! Pfad laut Sort-Marker. Passt alles, kommt die bisherige Datei nach `trash/<id>/original/`
//! und die kodierte Fassung (samt Begleitdateien wie `out.s2.mks`) an ihren Platz. Sonst
//! landet das Ergebnis als `reject` im Papierkorb. Beides meldet `vp.library.reencoded`.
//!
//! **Idempotenz:** Der Plan ([`ReencodePlan`]) steht vor dem ersten `rename` im Marker
//! `staging/<id>/sort.json` (`reencodes`); jede Stufe wird nach dem `rename` gespeichert. Eine
//! erneute Zustellung (auch nach einem Absturz zwischen den beiden `rename`) setzt dort fort,
//! Events behalten ihre IDs. Es wird nie überschrieben oder gelöscht.
//!
//! Der Aufrufer hält dieselbe Sperre wie bei Ablage und Nachsortieren.

use std::path::Path;

use vp_common::generated::{
    LibraryReencodedV1, LibraryReencodedV1Outcome, LibraryReencodedV1Reason, TrashAddedV1,
    TrashKind, Ulid, VerifyCompletedV1, VideoId,
};
use vp_common::paths::StorageRoot;

use super::library_index::{current_path, pending_move, set_current_path};
use super::marker::{
    AssignStage, ReencodeDecision, ReencodePlan, ReencodeStage, SidecarMove, SortMarker, Stage,
    TrashPlan,
};
use super::{
    LibraryEnv, LibraryError, SortEmitter, SortEnvelope, SortEvent, conv, free_target, hash_file,
    move_no_overwrite, new_ulid, save, stat_placed, trash, trash_plan, ulid,
};
use crate::trash::{TrashIndex, TrashState};

/// Ausgang von [`apply_reencode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReencodeOutcome {
    /// Kodierte Fassung liegt am neuen Pfad (auch bei wiederholtem Aufruf).
    Applied { path: String },
    /// Ergebnis liegt im Papierkorb, Bibliotheksdatei unverändert (auch bei wiederholtem Aufruf).
    Discarded { reason: LibraryReencodedV1Reason },
    /// Weder Plan noch Ergebnisdatei in `staging/`: nichts zu tun, kein Event.
    ResultMissing,
    /// Das Video hat keinen Sort-Marker (z. B. ohne Pipeline importiert): nichts verschoben,
    /// kein Event. Die Ergebnisdatei bleibt in `staging/`.
    NoMarker,
}

/// Setzt die kodierte Fassung aus `verify` ein oder verwirft sie (siehe Moduldoku).
///
/// Fehler sind vorübergehend (auch eine noch nicht abgeschlossene Ablage, Verschiebung oder
/// Zuordnung des Videos): erneut aufrufen, der Marker setzt fort.
pub async fn apply_reencode<E: SortEmitter>(
    event_id: &Ulid,
    verify: &VerifyCompletedV1,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<ReencodeOutcome, LibraryError> {
    let video_id = verify.video_id.0.as_str().to_owned();
    let dir = env.storage.to_physical(&format!("staging/{video_id}"))?;
    let Some(mut marker) =
        SortMarker::load(&dir).map_err(|e| LibraryError::Marker(e.to_string()))?
    else {
        tracing::warn!(%video_id, "re-encoded file without a sort marker; not touched");
        return Ok(ReencodeOutcome::NoMarker);
    };

    if let Some(i) = marker
        .reencodes
        .iter()
        .position(|p| p.verify_event_id == event_id.as_str())
    {
        return finish(&mut marker, i, &dir, env, emitter).await;
    }
    // Unfertigen Tausch eines anderen Events zuerst abschließen.
    finish_pending(&mut marker, &dir, env, emitter).await?;

    if !env.storage.to_physical(&verify.path)?.is_file() {
        tracing::warn!(%video_id, path = %verify.path.as_str(),
            "re-encoded file is missing; nothing to apply");
        return Ok(ReencodeOutcome::ResultMissing);
    }
    if marker.stage != Stage::Done
        || pending_move(&marker)
        || marker
            .assign
            .as_ref()
            .is_some_and(|a| a.stage != AssignStage::Done)
    {
        return Err(LibraryError::Marker(format!(
            "video {video_id} is still being placed, moved or assigned; re-encode will be retried"
        )));
    }

    // Planning may hash a large file: keep it off the async executor.
    let (plan_env, plan_marker, plan_verify, plan_event) = (
        env.clone(),
        marker.clone(),
        verify.clone(),
        event_id.to_string(),
    );
    let plan = tokio::task::spawn_blocking(move || {
        plan(&plan_env, &plan_marker, &plan_event, &plan_verify)
    })
    .await
    .map_err(|e| LibraryError::io("plan task", std::io::Error::other(e)))??;
    // Alle Werte müssen in die generierten Typen passen, sonst scheitert der Tausch jetzt
    // und nicht erst nach dem Verschieben.
    events(&plan, &video_id).map_err(LibraryError::Marker)?;
    marker.reencodes.push(plan);
    save(&marker, &dir)?;
    let i = marker.reencodes.len() - 1;
    finish(&mut marker, i, &dir, env, emitter).await
}

/// Schließt einen begonnenen, unfertigen Tausch ab (für `move_video`/`assign`, damit ein Video
/// nach einem Absturz zwischen den beiden `rename` nicht „unsichtbar“ bleibt).
pub(super) async fn finish_pending<E: SortEmitter>(
    marker: &mut SortMarker,
    dir: &Path,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<(), LibraryError> {
    if super::library_index::pending_reencode(marker) {
        let i = marker.reencodes.len() - 1;
        finish(marker, i, dir, env, emitter).await?;
    }
    Ok(())
}

fn outcome_of(plan: &ReencodePlan) -> ReencodeOutcome {
    match &plan.decision {
        ReencodeDecision::Apply { to, .. } => ReencodeOutcome::Applied { path: to.clone() },
        ReencodeDecision::Discard { reason, .. } => ReencodeOutcome::Discarded { reason: *reason },
    }
}

/// Setzt den Plan `marker.reencodes[i]` fort (verschieben, Events senden, Marker fortschreiben).
async fn finish<E: SortEmitter>(
    marker: &mut SortMarker,
    i: usize,
    dir: &Path,
    env: &LibraryEnv,
    emitter: &E,
) -> Result<ReencodeOutcome, LibraryError> {
    let video_id = marker.video_id.clone();
    let mut plan = marker.reencodes[i].clone();
    if plan.stage == ReencodeStage::Done {
        return Ok(outcome_of(&plan));
    }
    // Ein unbrauchbarer Plan (nur durch Handarbeit möglich) wird nicht fortgesetzt.
    events(&plan, &video_id).map_err(LibraryError::Marker)?;

    if plan.stage < ReencodeStage::OldTrashed {
        match &plan.decision {
            ReencodeDecision::Apply { .. } => {
                trash(&env.storage, TrashKind::Original, plan.old_trash.as_mut())?;
            }
            ReencodeDecision::Discard { .. } => {
                for t in &mut plan.result_trash {
                    trash(&env.storage, TrashKind::Reject, Some(t))?;
                }
            }
        }
        plan.stage = ReencodeStage::OldTrashed;
        marker.reencodes[i] = plan.clone();
        save(marker, dir)?;
    }
    if plan.stage < ReencodeStage::Placed {
        if let ReencodeDecision::Apply { to, sidecars, .. } = &mut plan.decision {
            let from = plan.verify.path.to_string();
            move_no_overwrite(&env.storage, &from, to)?.ok_or_else(|| {
                LibraryError::io(
                    format!("re-encoded file {from}"),
                    std::io::Error::from(std::io::ErrorKind::NotFound),
                )
            })?;
            for s in sidecars.iter_mut() {
                let from = s.from.clone();
                if move_no_overwrite(&env.storage, &from, &mut s.to)?.is_none() {
                    tracing::warn!(%video_id, path = %from, "sidecar file vanished; skipped");
                }
            }
            plan.placed = Some(stat_placed(&env.storage, to)?);
        }
        plan.stage = ReencodeStage::Placed;
        marker.reencodes[i] = plan.clone();
        save(marker, dir)?;
    }
    let evs = events(&plan, &video_id).map_err(LibraryError::Marker)?;
    for (k, ev) in evs.iter().enumerate().skip(plan.emitted) {
        emitter.emit(ev).await?;
        plan.emitted = k + 1;
        marker.reencodes[i] = plan.clone();
        save(marker, dir)?;
    }
    // From here on the marker describes the file now in the library (7.6: next re-encode
    // starts from its hash); done in one atomic save together with the stage.
    if let ReencodeDecision::Apply { to, .. } = &plan.decision {
        set_current_path(marker, to.clone());
        marker.sha256 = Some(plan.verify.sha256.to_string());
        marker.placed = plan.placed;
    }
    plan.stage = ReencodeStage::Done;
    marker.reencodes[i] = plan.clone();
    save(marker, dir)?;
    Ok(outcome_of(&plan))
}

/// Verwerfen mit Grund (noch ohne Papierkorb-Pläne).
struct Discard {
    reason: LibraryReencodedV1Reason,
    detail: String,
}

/// Prüft den aktuellen Stand und plant Tausch oder Verwerfen.
pub(super) fn plan(
    env: &LibraryEnv,
    marker: &SortMarker,
    event_id: &str,
    verify: &VerifyCompletedV1,
) -> Result<ReencodePlan, LibraryError> {
    let video_id = marker.video_id.as_str();
    let source_sha256 = verify
        .source_sha256
        .as_ref()
        .map(|h| h.to_string())
        .ok_or_else(|| LibraryError::Marker("verify.completed without source_sha256".into()))?;
    let verify_path = verify.path.to_string();

    let mut previous_sha256 = None;
    let mut previous_placed = None;
    let check: Result<(String, u64), (Discard, String)> = match current_path(marker) {
        None => Err((
            Discard {
                reason: LibraryReencodedV1Reason::SourceMissing,
                detail: "video has no file in the library".into(),
            },
            verify.original_path.to_string(),
        )),
        Some(cur) => {
            let phys = env.storage.to_physical(&cur)?;
            match std::fs::metadata(&phys) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Err((missing_reason(env, video_id, &cur)?, cur))
                }
                Err(e) => return Err(LibraryError::io(format!("stat {cur}"), e)),
                Ok(meta) if !meta.is_file() => Err((
                    Discard {
                        reason: LibraryReencodedV1Reason::SourceMissing,
                        detail: format!("{cur} is not a file"),
                    },
                    cur,
                )),
                Ok(_) => {
                    let stat = stat_placed(&env.storage, &cur)?;
                    previous_placed = Some(stat);
                    // Stored hash counts only while size and mtime are unchanged (7.6).
                    let known = marker
                        .placed
                        .filter(|p| *p == stat)
                        .and(marker.sha256.clone());
                    let actual = match known {
                        Some(h) => h,
                        None => hash_file(&phys)
                            .map_err(|e| LibraryError::io(format!("hash {cur}"), e))?,
                    };
                    previous_sha256 = Some(actual.clone());
                    if actual == source_sha256 {
                        Ok((cur, stat.size_bytes))
                    } else {
                        Err((
                            Discard {
                                reason: LibraryReencodedV1Reason::SourceChanged,
                                detail: format!(
                                    "library file {cur} has sha256 {actual}, encoded from {source_sha256}"
                                ),
                            },
                            cur,
                        ))
                    }
                }
            }
        }
    };

    let mut plan = ReencodePlan {
        verify_event_id: event_id.to_owned(),
        verify: verify.clone(),
        decision: ReencodeDecision::Discard {
            reason: LibraryReencodedV1Reason::SourceMissing,
            detail: String::new(),
        },
        previous_path: String::new(),
        old_trash: None,
        result_trash: Vec::new(),
        previous_sha256,
        previous_placed,
        placed: None,
        event_id: new_ulid(),
        stage: ReencodeStage::Planned,
        emitted: 0,
    };
    let sidecars = sidecar_files(&env.storage, &verify_path)?;
    match check {
        Ok((cur, size_before)) => {
            let (to, moves) = target(env, &cur, &verify_path, &sidecars)?;
            plan.previous_path = cur.clone();
            plan.old_trash = trash_plan(env, video_id, video_id, TrashKind::Original, &cur)
                .map_err(LibraryError::Marker)?;
            plan.decision = ReencodeDecision::Apply {
                to,
                size_before,
                sidecars: moves,
            };
        }
        Err((discard, previous)) => {
            plan.previous_path = previous;
            for from in std::iter::once(&verify_path).chain(&sidecars) {
                plan.result_trash.extend(
                    trash_plan(env, video_id, video_id, TrashKind::Reject, from)
                        .map_err(LibraryError::Marker)?,
                );
            }
            plan.decision = ReencodeDecision::Discard {
                reason: discard.reason,
                detail: discard.detail,
            };
        }
    }
    Ok(plan)
}

/// Why the library file is gone: replaced, trashed or just missing (trash index, 7.6).
fn missing_reason(
    env: &LibraryEnv,
    video_id: &str,
    current: &str,
) -> Result<Discard, LibraryError> {
    let entries = TrashIndex::new(&env.storage)
        .list()
        .map_err(|e| LibraryError::io("read trash index", e))?;
    let entry = entries
        .iter()
        .rev()
        .find(|e| e.video_id == video_id && e.original_path == current);
    Ok(match entry {
        Some(e) if e.kind == TrashKind::Replaced => Discard {
            reason: LibraryReencodedV1Reason::VideoReplaced,
            detail: format!("library file {current} was replaced by another video"),
        },
        Some(e) if !matches!(e.state, TrashState::Restored { .. }) => Discard {
            reason: LibraryReencodedV1Reason::VideoTrashed,
            detail: format!("library file {current} is in the trash ({})", e.path),
        },
        _ => Discard {
            reason: LibraryReencodedV1Reason::SourceMissing,
            detail: format!("library file {current} does not exist"),
        },
    })
}

/// Begleitdateien des Ergebnisses in `staging/<id>/` (`<Stamm>.s2.mks` neben `<Stamm>.mp4`).
fn sidecar_files(storage: &StorageRoot, result: &str) -> Result<Vec<String>, LibraryError> {
    let (dir, file) = result.rsplit_once('/').unwrap_or(("", result));
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let prefix = format!("{stem}.");
    let rd = match std::fs::read_dir(storage.to_physical(dir)?) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(LibraryError::io(format!("list {dir}"), e)),
    };
    let mut out = Vec::new();
    for item in rd {
        let item = item.map_err(|e| LibraryError::io(format!("list {dir}"), e))?;
        let Some(name) = item.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name != file
            && name.starts_with(&prefix)
            && !name.starts_with(super::marker::MARKER_FILE)
            && !name.ends_with(".part")
            && item.path().is_file()
        {
            out.push(format!("{dir}/{name}"));
        }
    }
    out.sort();
    Ok(out)
}

/// Zielpfad der eingesetzten Datei (gleicher Ordner und Stamm, Endung des Ergebnisses) und
/// Zielpfade der Begleitdateien daneben. Nie überschreiben (7.2 Schritt 6).
fn target(
    env: &LibraryEnv,
    current: &str,
    result: &str,
    sidecars: &[String],
) -> Result<(String, Vec<SidecarMove>), LibraryError> {
    let (dir, file) = current.rsplit_once('/').unwrap_or(("", current));
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let ext = result
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map_or(crate::naming::LIBRARY_EXTENSION, |(_, e)| e);
    let join = |name: String| {
        if dir.is_empty() {
            name
        } else {
            format!("{dir}/{name}")
        }
    };
    let wanted = join(format!("{stem}.{ext}"));
    // The old file leaves its place at the swap: same path stays.
    let to = if wanted == current {
        wanted
    } else {
        free_target(&env.storage, &wanted)?
    };
    let to_stem = to
        .rsplit('/')
        .next()
        .map_or(stem, |f| f.rsplit_once('.').map_or(f, |(s, _)| s));
    let result_stem = result
        .rsplit('/')
        .next()
        .map_or("", |f| f.rsplit_once('.').map_or(f, |(s, _)| s));
    let mut moves = Vec::new();
    for from in sidecars {
        let name = from.rsplit('/').next().unwrap_or(from);
        let rest = name.strip_prefix(result_stem).unwrap_or(name);
        moves.push(SidecarMove {
            from: from.clone(),
            to: free_target(&env.storage, &join(format!("{to_stem}{rest}")))?,
        });
    }
    Ok((to, moves))
}

/// Events des Tauschs in Sendereihenfolge (`trash.added` zuerst), mit festen IDs.
fn events(plan: &ReencodePlan, video_id: &str) -> Result<Vec<SortEnvelope>, String> {
    let video = VideoId(ulid(video_id)?);
    let causation_id = ulid(&plan.verify_event_id)?;
    let env = |id: &str, event| -> Result<SortEnvelope, String> {
        Ok(SortEnvelope {
            id: ulid(id)?,
            causation_id: causation_id.clone(),
            video_id: Some(video.clone()),
            event,
        })
    };
    let trash_event = |t: &TrashPlan, kind| -> Result<SortEnvelope, String> {
        env(
            &t.event_id,
            SortEvent::TrashAdded(TrashAddedV1 {
                kind,
                original_path: conv(t.from.as_str().try_into())?,
                path: conv(t.to.as_str().try_into())?,
                size_bytes: t.size_bytes,
                trash_id: ulid(&t.trash_id)?,
                video_id: Some(VideoId(ulid(&t.video_id)?)),
            }),
        )
    };
    let v = &plan.verify;
    let mut out = Vec::new();
    let reencoded = match &plan.decision {
        ReencodeDecision::Apply {
            to, size_before, ..
        } => {
            for t in plan.old_trash.iter().filter(|t| !t.skipped) {
                out.push(trash_event(t, TrashKind::Original)?);
            }
            LibraryReencodedV1 {
                detail: None,
                encode_seconds: Some(v.encode_seconds),
                outcome: LibraryReencodedV1Outcome::Applied,
                path: Some(conv(to.as_str().try_into())?),
                previous_path: conv(plan.previous_path.as_str().try_into())?,
                profile: v.profile.clone(),
                reason: None,
                result: Some(v.result.clone()),
                settings: Some(v.settings.clone()),
                sha256: Some(v.sha256.clone()),
                size_after: Some(plan.placed.map_or(v.result.size_bytes, |p| p.size_bytes)),
                size_before: Some(*size_before),
                source_sha256: v.source_sha256.clone(),
                video_id: v.video_id.clone(),
                warnings: v.warnings.clone(),
            }
        }
        ReencodeDecision::Discard { reason, detail } => {
            for t in plan.result_trash.iter().filter(|t| !t.skipped) {
                out.push(trash_event(t, TrashKind::Reject)?);
            }
            LibraryReencodedV1 {
                detail: Some(detail.clone()),
                encode_seconds: None,
                outcome: LibraryReencodedV1Outcome::Discarded,
                path: None,
                previous_path: conv(plan.previous_path.as_str().try_into())?,
                profile: v.profile.clone(),
                reason: Some(*reason),
                result: None,
                settings: None,
                sha256: None,
                size_after: None,
                size_before: None,
                source_sha256: v.source_sha256.clone(),
                video_id: v.video_id.clone(),
                warnings: Vec::new(),
            }
        }
    };
    out.push(env(&plan.event_id, SortEvent::Reencoded(reencoded))?);
    Ok(out)
}
