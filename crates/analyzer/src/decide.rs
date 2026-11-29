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
    AnalyzerConfigProfileRule, CatalogVideoGetRequestV1, EncodeProfile, EncodeRequestedV1,
    Envelope, MatchCandidate, MatchCompletedV1, QualityComparison, VideoDuplicateDetectedV1,
    VideoId, VideoUniqueV1,
};
use vp_common::message::Message;
use vp_common::nats::{EventContext, NatsError, QueryClient, QueryError, Source, build_envelope};
use vp_common::paths::StorageRoot;
use vp_common::probe::{ProbeRunner, Prober};

use crate::ingest::marker::{Decision, IngestMarker, Stage};
use crate::ingest::{Emit, IngestError};
use crate::profile::select_profile;
use crate::quality::{QualityConfig, VideoQuality, compare, quality_from_media};

/// Konfigurationsstand für eine Entscheidung (Snapshot aus Analyzer- und Encoder-Konfiguration).
#[derive(Debug, Clone, Default)]
pub struct DecideConfig {
    pub rules: Vec<AnalyzerConfigProfileRule>,
    pub default_profile: String,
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
        let mut dir = self.dir("work", &id);
        let mut m = match IngestMarker::load(&dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                dir = self.dir("duplicates", &id);
                IngestMarker::load(&dir).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        DecideError::Permanent(format!("unbekanntes Video {id}"))
                    } else {
                        io_err(&dir)(e)
                    }
                })?
            }
            Err(e) => return Err(io_err(&dir)(e)),
        };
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
                Stage::EncodeRequested | Stage::DuplicateDetected => {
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

    /// Baut die Entscheidung samt Umschlägen (ohne Seiteneffekte auf Dateien/NATS).
    async fn decide(
        &self,
        m: &mut IngestMarker,
        env: &Envelope,
        ev: &MatchCompletedV1,
        cfg: &DecideConfig,
    ) -> Result<Decision, DecideError> {
        let probe = self.probe_of(m).await?;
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
    ) -> Result<vp_common::probe::ProbeInfo, DecideError> {
        if let Some(p) = &m.probe {
            return Ok(p.clone());
        }
        let file = self
            .root
            .to_physical(&format!("work/{}/{}", m.video_id, m.file_name()))
            .map_err(invalid)?;
        let probe = self
            .prober
            .probe(&file)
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
