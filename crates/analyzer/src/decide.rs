//! Duplikat-Entscheidung nach `vp.match.completed` (Design-Doc 5.6–5.8, 4.4).
//!
//! - Kein Treffer: `vp.video.unique` + `vp.encode.requested.<profil>`, Datei bleibt in `work/`.
//! - Treffer: Qualitätsvergleich mit den Quell-Metadaten des Bestandsvideos (Catalog-Abfrage),
//!   Ordner `work/<id>/` → `duplicates/<id>/` per atomarem `rename`, `vp.video.duplicate_detected`.
//!
//! Idempotenz: Die Entscheidung samt Umschlägen steht im Marker (`decision`), bevor etwas
//! verschoben oder gesendet wird. Wiederholungen senden nur die gespeicherten Umschläge
//! (gleiche Event-IDs → JetStream-Dedupe) und verschieben nie ein zweites Mal.
//! Nichts wird gelöscht oder kodiert.

use std::path::{Path, PathBuf};

use serde_json::json;
use vp_common::generated::{
    AnalyzerConfigProfileRule, CatalogVideoGetRequestV1, DuplicateResolution, DuplicateResolveV1,
    EncodeProfile, EncodeRequestedV1, Envelope, JobRetryV1, JobStage, MatchCandidate,
    MatchCompletedV1, QualityComparison, VideoDuplicateDetectedV1, VideoId, VideoUniqueV1,
};
use vp_common::message::Message;
use vp_common::nats::{EventContext, NatsError, QueryClient, QueryError, Source, build_envelope};
use vp_common::paths::StorageRoot;
use vp_common::probe::{ProbeRunner, Prober};

use crate::ingest::marker::{Decision, IngestMarker, ResolutionInfo, RetryPlan, Stage};
use crate::ingest::{Emit, IngestError};
use crate::profile::select_profile;
use crate::quality::{QualityConfig, VideoQuality, compare, quality_from_media};

/// Konfigurationsstand für eine Entscheidung (Snapshot aus Analyzer- und Encoder-Konfiguration).
#[derive(Debug, Clone, Default)]
pub struct DecideConfig {
    pub rules: Vec<AnalyzerConfigProfileRule>,
    pub default_profile: String,
    /// Names of the configured encoder profiles (validates `job.retry.profile`).
    pub profiles: Vec<String>,
    pub quality: QualityConfig,
}

/// Ergebnis einer Entscheidung.
#[derive(Debug, Clone, PartialEq)]
pub enum DecideOutcome {
    /// `video.unique` und `encode.requested.<profil>` gesendet.
    Unique { video_id: String, profile: String },
    /// Duplikat; Datei liegt unter `duplicates/<id>/`, `duplicate_detected` gesendet.
    Duplicate {
        video_id: String,
        existing_video_id: String,
    },
    /// Das Video war schon entschieden; nichts getan.
    AlreadyDecided { video_id: String },
}

/// Ergebnis von `vp.duplicate.resolve`.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolveOutcome {
    /// Datei liegt wieder unter `work/<id>/`, `encode.requested.<profil>` gesendet.
    Requeued {
        video_id: String,
        profile: String,
        /// Nur bei `replace`: das ersetzte Bestandsvideo.
        replaces: Option<String>,
    },
    /// `discard`/`defer`: nichts getan (Verwerfen erledigt der Sorter).
    NoAction,
    /// Das Duplikat wurde schon mit einem anderen Command aufgelöst; nichts getan.
    AlreadyResolved,
}

/// Result of `vp.job.retry`.
#[derive(Debug, Clone, PartialEq)]
pub enum RetryOutcome {
    /// `encode.requested.<profile>` sent (again) for the rejected video.
    Requeued { video_id: String, profile: String },
    /// Other stage than `encode`; not the analyzer's job.
    NotMine,
    /// The catalog does not report the video as `REJECTED` (running jobs are the encoder's).
    NotApplicable { video_id: String },
}

#[derive(Debug, thiserror::Error)]
pub enum DecideError {
    /// Später erneut versuchen (Catalog/NATS/Dateisystem vorübergehend nicht verfügbar).
    #[error("vorübergehend: {0}")]
    Retry(String),
    /// Wiederholen hilft nicht.
    #[error("dauerhaft: {0}")]
    Permanent(String),
}

impl From<IngestError> for DecideError {
    fn from(e: IngestError) -> Self {
        match e {
            IngestError::Io { .. } | IngestError::Nats(_) => Self::Retry(e.to_string()),
            IngestError::CrossDevice { .. } | IngestError::Path(_) | IngestError::Invalid(_) => {
                Self::Permanent(e.to_string())
            }
        }
    }
}

impl From<NatsError> for DecideError {
    fn from(e: NatsError) -> Self {
        Self::Retry(e.to_string())
    }
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> DecideError + '_ {
    move |e| DecideError::Retry(format!("{}: {e}", path.display()))
}

fn invalid(e: impl std::fmt::Display) -> DecideError {
    DecideError::Permanent(e.to_string())
}

/// Entscheidet nach `vp.match.completed`.
pub struct Decider<E: Emit, Q: QueryClient, P: ProbeRunner> {
    root: StorageRoot,
    emit: E,
    queries: Q,
    prober: Prober<P>,
    source: Source,
    /// Eine Entscheidung nach der anderen.
    serial: tokio::sync::Mutex<()>,
}

impl<E: Emit, Q: QueryClient, P: ProbeRunner> Decider<E, Q, P> {
    pub fn new(root: StorageRoot, emit: E, queries: Q, prober: Prober<P>, source: Source) -> Self {
        Self {
            root,
            emit,
            queries,
            prober,
            source,
            serial: tokio::sync::Mutex::new(()),
        }
    }

    fn dir(&self, area: &str, id: &str) -> PathBuf {
        self.root.root().join(area).join(id)
    }

    /// Verarbeitet ein `match.completed`; `env` ist dessen Umschlag (Verursacher der Folge-Events).
    pub async fn on_match_completed(
        &self,
        env: &Envelope,
        ev: &MatchCompletedV1,
        cfg: &DecideConfig,
    ) -> Result<DecideOutcome, DecideError> {
        let _serial = self.serial.lock().await;
        let id = ev.video_id.0.to_string();
        let (mut dir, mut m) = self.load_marker(&id)?;
        loop {
            match m.stage {
                Stage::Created | Stage::Moved | Stage::Ingested | Stage::Probed => {
                    return Err(DecideError::Retry(format!(
                        "Ingest von {id} noch nicht abgeschlossen"
                    )));
                }
                Stage::Rejecting | Stage::Rejected => {
                    return Err(DecideError::Permanent(format!("{id} wurde abgewiesen")));
                }
                Stage::EncodeRequested
                | Stage::DuplicateDetected
                | Stage::Resolving
                | Stage::Resolved => {
                    tracing::debug!(video_id = %id, stage = ?m.stage, "match.completed für bereits entschiedenes Video ignoriert");
                    return Ok(DecideOutcome::AlreadyDecided { video_id: id });
                }
                Stage::Done => {
                    let decision = self.decide(&mut m, env, ev, cfg).await?;
                    m.decision = Some(decision);
                    m.stage = Stage::Deciding;
                    m.save(&dir).map_err(io_err(&dir))?;
                }
                Stage::Deciding => match m.decision.clone() {
                    Some(Decision::Unique {
                        profile,
                        unique,
                        encode,
                    }) => {
                        self.emit.emit::<VideoUniqueV1>(&unique).await?;
                        self.emit
                            .emit_to::<EncodeRequestedV1>(&profile, &encode)
                            .await?;
                        m.stage = Stage::EncodeRequested;
                        m.save(&dir).map_err(io_err(&dir))?;
                        return Ok(DecideOutcome::Unique {
                            video_id: id,
                            profile,
                        });
                    }
                    Some(Decision::Duplicate { .. }) => {
                        // Marker zuerst speichern, dann verschieben: er wandert mit dem Ordner.
                        m.stage = Stage::DuplicateMoving;
                        m.save(&dir).map_err(io_err(&dir))?;
                    }
                    None => return Err(invalid(format!("{id}: Deciding ohne Entscheidung"))),
                },
                Stage::DuplicateMoving => {
                    let Some(Decision::Duplicate { detected }) = m.decision.clone() else {
                        return Err(invalid(format!("{id}: DuplicateMoving ohne Entscheidung")));
                    };
                    let target = self.dir("duplicates", &id);
                    if dir != target {
                        self.move_dir(&dir, &target)?;
                        dir = target;
                    }
                    self.emit
                        .emit::<VideoDuplicateDetectedV1>(&detected)
                        .await?;
                    m.stage = Stage::DuplicateDetected;
                    m.save(&dir).map_err(io_err(&dir))?;
                    let existing = detected
                        .data
                        .get("existing_video_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    return Ok(DecideOutcome::Duplicate {
                        video_id: id,
                        existing_video_id: existing,
                    });
                }
            }
        }
    }

    /// Marker des Videos unter `work/<id>/` bzw. `duplicates/<id>/`.
    fn load_marker(&self, id: &str) -> Result<(PathBuf, IngestMarker), DecideError> {
        let work = self.dir("work", id);
        match IngestMarker::load(&work) {
            Ok(m) => return Ok((work, m)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&work)(e)),
        }
        let dup = self.dir("duplicates", id);
        match IngestMarker::load(&dup) {
            Ok(m) => Ok((dup, m)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(DecideError::Permanent(format!("unbekanntes Video {id}")))
            }
            Err(e) => Err(io_err(&dup)(e)),
        }
    }

    /// Verarbeitet `vp.duplicate.resolve`; `env` ist der Umschlag des Commands.
    ///
    /// `replace`/`not_duplicate`: Ordner `duplicates/<id>/` → `work/<id>/` (ein atomarer `rename`),
    /// danach `encode.requested.<profil>`. Der Umschlag steht vor dem Verschieben im Marker, so
    /// erreicht jede Wiederholung desselben Commands denselben Endzustand mit derselben Event-ID.
    pub async fn on_duplicate_resolve(
        &self,
        env: &Envelope,
        cmd: &DuplicateResolveV1,
        cfg: &DecideConfig,
    ) -> Result<ResolveOutcome, DecideError> {
        let _serial = self.serial.lock().await;
        let id = cmd.video_id.0.to_string();
        let (mut dir, mut m) = self.load_marker(&id)?;
        let command_id = env.id.to_string();
        match m.stage {
            Stage::DuplicateDetected | Stage::Resolving | Stage::Resolved => {}
            _ => {
                return Err(invalid(format!(
                    "{id}: Video wartet nicht auf eine Duplikat-Entscheidung"
                )));
            }
        }
        if let Some(res) = &m.resolution
            && res.command_id != command_id
        {
            tracing::warn!(video_id = %id, command_id = %command_id, first = %res.command_id,
                "Duplikat wurde schon aufgelöst; Command ignoriert");
            return Ok(ResolveOutcome::AlreadyResolved);
        }
        self.check_pair(&m, &id, cmd)?;
        let replaces = match cmd.action {
            DuplicateResolution::Discard | DuplicateResolution::Defer => {
                return Ok(ResolveOutcome::NoAction);
            }
            DuplicateResolution::Replace => Some(cmd.existing_video_id.0.to_string()),
            DuplicateResolution::NotDuplicate => None,
        };
        if m.stage == Stage::DuplicateDetected {
            let file = dir.join(m.file_name());
            let probe = self.probe_of(&mut m, &file).await?;
            let profile = select_profile(&probe, &cfg.rules, &cfg.default_profile);
            let encode_profile = EncodeProfile::try_from(profile.as_str())
                .map_err(|e| invalid(format!("ungültiges Profil {profile:?}: {e}")))?;
            let mut data = json!({
                "video_id": m.video_id,
                "profile": encode_profile,
                "path": format!("work/{}/{}", m.video_id, m.file_name()),
                "original_name": m.original_name,
                "inbox_relpath": m.inbox_relpath,
                "source_probe": probe,
            });
            if let Some(r) = &replaces {
                data["replaces_video_id"] = json!(r);
            }
            let encode_payload: EncodeRequestedV1 = payload(data)?;
            let encode =
                build_envelope(&encode_payload, &self.source, &EventContext::caused_by(env))?;
            m.last_event_id = Some(encode.id.to_string());
            m.resolution = Some(ResolutionInfo {
                command_id,
                action: cmd.action.to_string(),
                existing_video_id: cmd.existing_video_id.0.to_string(),
                profile,
                encode: Box::new(encode),
            });
            // Marker zuerst speichern, dann verschieben: er wandert mit dem Ordner.
            m.stage = Stage::Resolving;
            m.save(&dir).map_err(io_err(&dir))?;
        }
        let Some(res) = m.resolution.clone() else {
            return Err(invalid(format!("{id}: Resolving ohne Auflösung")));
        };
        if m.stage == Stage::Resolving {
            let target = self.dir("work", &id);
            if dir != target {
                self.move_dir(&dir, &target)?;
                dir = target;
            }
        }
        self.emit
            .emit_to::<EncodeRequestedV1>(&res.profile, &res.encode)
            .await?;
        if m.stage != Stage::Resolved {
            m.stage = Stage::Resolved;
            m.save(&dir).map_err(io_err(&dir))?;
        }
        Ok(ResolveOutcome::Requeued {
            video_id: id,
            profile: res.profile,
            replaces,
        })
    }

    /// Handles `vp.job.retry` with `stage: encode` for a video the encoder rejected (#127):
    /// sends `encode.requested.<profile>` again; the catalog projection marks the reject `RETRIED`.
    ///
    /// The envelope is stored in the marker before sending, so a redelivered command re-sends the
    /// same event ID (JetStream dedupe, catalog dedupe).
    pub async fn on_job_retry(
        &self,
        env: &Envelope,
        cmd: &JobRetryV1,
        cfg: &DecideConfig,
    ) -> Result<RetryOutcome, DecideError> {
        if cmd.stage != JobStage::Encode {
            return Ok(RetryOutcome::NotMine);
        }
        let _serial = self.serial.lock().await;
        let id = cmd.video_id.0.to_string();
        let command_id = env.id.to_string();
        let work = self.dir("work", &id);
        let marker = match IngestMarker::load(&work) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io_err(&work)(e)),
        };
        // Redelivery: the first delivery already stored the plan; the catalog status has moved on.
        if let Some(plan) = marker
            .as_ref()
            .and_then(|m| m.retries.iter().find(|r| r.command_id == command_id))
        {
            self.emit
                .emit_to::<EncodeRequestedV1>(&plan.profile, &plan.encode)
                .await?;
            return Ok(RetryOutcome::Requeued {
                video_id: id,
                profile: plan.profile.clone(),
            });
        }
        let status = self
            .queries
            .request(&CatalogVideoGetRequestV1 {
                video_id: cmd.video_id.clone(),
            })
            .await
            .map_err(|e| query_error(&e))?
            .status;
        if status.as_str() != "REJECTED" {
            tracing::debug!(video_id = %id, status = status.as_str(), "job.retry(encode): video not rejected, ignored");
            return Ok(RetryOutcome::NotApplicable { video_id: id });
        }
        let Some(mut m) = marker else {
            tracing::warn!(video_id = %id, "job.retry(encode): no ingest marker under work/");
            return Err(invalid(format!("{id}: kein Arbeitsordner unter work/")));
        };
        if !work.join(m.file_name()).exists() {
            tracing::warn!(video_id = %id, "job.retry(encode): original missing");
            return Err(invalid(format!("{id}: Original fehlt in work/")));
        }
        let file = work.join(m.file_name());
        let probe = self.probe_of(&mut m, &file).await?;
        let profile = match &cmd.profile {
            Some(p) => {
                let name: &str = p;
                if !cfg.profiles.iter().any(|n| n == name) {
                    tracing::error!(video_id = %id, profile = name, "job.retry(encode): unknown profile");
                    return Err(invalid(format!("{id}: unbekanntes Profil {name}")));
                }
                name.to_owned()
            }
            None => select_profile(&probe, &cfg.rules, &cfg.default_profile),
        };
        let encode_profile = EncodeProfile::try_from(profile.as_str())
            .map_err(|e| invalid(format!("ungültiges Profil {profile:?}: {e}")))?;
        let mut data = json!({
            "video_id": m.video_id,
            "profile": encode_profile,
            "path": format!("work/{}/{}", m.video_id, m.file_name()),
            "original_name": m.original_name,
            "inbox_relpath": m.inbox_relpath,
            "source_probe": probe,
        });
        if let Some(r) = m.resolution.as_ref().filter(|r| r.action == "replace") {
            data["replaces_video_id"] = json!(r.existing_video_id);
        }
        let encode_payload: EncodeRequestedV1 = payload(data)?;
        let encode = build_envelope(&encode_payload, &self.source, &EventContext::caused_by(env))?;
        m.last_event_id = Some(encode.id.to_string());
        m.retries.push(RetryPlan {
            command_id,
            profile: profile.clone(),
            encode: Box::new(encode.clone()),
        });
        m.save(&work).map_err(io_err(&work))?;
        self.emit
            .emit_to::<EncodeRequestedV1>(&profile, &encode)
            .await?;
        Ok(RetryOutcome::Requeued {
            video_id: id,
            profile,
        })
    }

    /// Bestandsvideo des Commands gegen das gespeicherte `duplicate_detected` prüfen.
    fn check_pair(
        &self,
        m: &IngestMarker,
        id: &str,
        cmd: &DuplicateResolveV1,
    ) -> Result<(), DecideError> {
        let stored = match &m.decision {
            Some(Decision::Duplicate { detected }) => detected
                .data
                .get("existing_video_id")
                .and_then(|v| v.as_str()),
            _ => None,
        };
        match stored {
            Some(s) if s != cmd.existing_video_id.0.as_str() => Err(invalid(format!(
                "{id}: existing_video_id {} passt nicht zum erkannten Bestand {s}",
                *cmd.existing_video_id.0
            ))),
            Some(_) => Ok(()),
            None => {
                tracing::warn!(video_id = %id, "kein gespeicherter Bestand im Marker; Command wird vertraut");
                Ok(())
            }
        }
    }

    /// Baut die Entscheidung samt Umschlägen (ohne Seiteneffekte auf Dateien/NATS).
    async fn decide(
        &self,
        m: &mut IngestMarker,
        env: &Envelope,
        ev: &MatchCompletedV1,
        cfg: &DecideConfig,
    ) -> Result<Decision, DecideError> {
        let file = self
            .root
            .to_physical(&format!("work/{}/{}", m.video_id, m.file_name()))
            .map_err(invalid)?;
        let probe = self.probe_of(m, &file).await?;
        let existing = match ev.candidates.first() {
            Some(candidate) => self.existing_quality(candidate).await?,
            None => None,
        };
        let mut ctx = EventContext::for_video(&ev.video_id);
        ctx.causation_id = Some(env.id.clone());
        let (Some(candidate), Some(existing)) = (ev.candidates.first(), existing) else {
            return self.unique_decision(m, &ev.video_id, &probe, cfg, ctx);
        };
        let new = VideoQuality::from(&probe);
        let comparison = QualityComparison::from(&compare(&new, &existing, &cfg.quality));
        let payload: VideoDuplicateDetectedV1 = payload(json!({
            "video_id": m.video_id,
            "existing_video_id": candidate.video_id,
            "match_type": candidate.match_type,
            "query_match_pct": candidate.query_match_pct,
            "target_match_pct": candidate.target_match_pct,
            "thresholds": ev.thresholds,
            "comparison": comparison,
            "path": format!("duplicates/{}/{}", m.video_id, m.file_name()),
        }))?;
        let detected = build_envelope(&payload, &self.source, &ctx)?;
        m.last_event_id = Some(detected.id.to_string());
        Ok(Decision::Duplicate {
            detected: Box::new(detected),
        })
    }

    fn unique_decision(
        &self,
        m: &mut IngestMarker,
        video_id: &VideoId,
        probe: &vp_common::probe::ProbeInfo,
        cfg: &DecideConfig,
        ctx: EventContext,
    ) -> Result<Decision, DecideError> {
        let profile = select_profile(probe, &cfg.rules, &cfg.default_profile);
        let encode_profile = EncodeProfile::try_from(profile.as_str())
            .map_err(|e| invalid(format!("ungültiges Profil {profile:?}: {e}")))?;
        let unique_payload = VideoUniqueV1 {
            video_id: video_id.clone(),
            encode_profile: Some(encode_profile),
        };
        let unique = build_envelope(&unique_payload, &self.source, &ctx)?;
        let mut encode_ctx = ctx;
        encode_ctx.causation_id = Some(unique.id.clone());
        let encode_payload: EncodeRequestedV1 = payload(json!({
            "video_id": m.video_id,
            "profile": profile,
            "path": format!("work/{}/{}", m.video_id, m.file_name()),
            "original_name": m.original_name,
            "inbox_relpath": m.inbox_relpath,
            "source_probe": probe,
        }))?;
        let encode = build_envelope(&encode_payload, &self.source, &encode_ctx)?;
        m.last_event_id = Some(encode.id.to_string());
        Ok(Decision::Unique {
            profile,
            unique: Box::new(unique),
            encode: Box::new(encode),
        })
    }

    /// Probe aus dem Marker; fehlt sie (Ingest vor diesem Feature), wird einmal neu geprobt.
    async fn probe_of(
        &self,
        m: &mut IngestMarker,
        file: &Path,
    ) -> Result<vp_common::probe::ProbeInfo, DecideError> {
        if let Some(p) = &m.probe {
            return Ok(p.clone());
        }
        let probe = self
            .prober
            .probe(file)
            .await
            .map_err(|e| DecideError::Retry(format!("Probe fehlgeschlagen: {e}")))?;
        m.probe = Some(probe.clone());
        Ok(probe)
    }

    /// Qualität des Bestandsvideos; `None`, wenn es nicht (mehr) existiert.
    async fn existing_quality(
        &self,
        candidate: &MatchCandidate,
    ) -> Result<Option<VideoQuality>, DecideError> {
        let req = CatalogVideoGetRequestV1 {
            video_id: candidate.video_id.clone(),
        };
        match self.queries.request(&req).await {
            Ok(video) => Ok(Some(quality_from_media(&video.source, video.duration_s))),
            Err(e) if e.is_not_found() => {
                tracing::warn!(
                    existing = candidate.video_id.0.as_str(),
                    "Bestandsvideo nicht im Catalog; wird als kein Treffer behandelt"
                );
                Ok(None)
            }
            Err(e) => Err(query_error(&e)),
        }
    }

    /// Verschiebt den Ordner atomar; ist die Quelle weg und das Ziel da, war es schon geschehen.
    fn move_dir(&self, from: &Path, to: &Path) -> Result<(), DecideError> {
        if !from.exists() && to.exists() {
            return Ok(());
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        std::fs::rename(from, to).map_err(|e| {
            if e.kind() == std::io::ErrorKind::CrossesDevices {
                DecideError::Permanent(format!(
                    "{} und {} liegen auf verschiedenen Dateisystemen; die Pipeline kopiert und löscht nie",
                    from.display(),
                    to.display()
                ))
            } else {
                io_err(from)(e)
            }
        })
    }
}

fn query_error(e: &QueryError) -> DecideError {
    if e.is_retryable() {
        DecideError::Retry(e.to_string())
    } else {
        DecideError::Permanent(e.to_string())
    }
}

fn payload<M: Message>(value: serde_json::Value) -> Result<M, DecideError> {
    serde_json::from_value(value).map_err(|e| invalid(format!("{}: {e}", M::TYPE)))
}
