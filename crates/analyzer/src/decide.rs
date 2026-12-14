//! Duplikat-Entscheidung nach `vp.match.completed` (Design-Doc 5.6–5.8, 4.4).
//!
//! - Kein Treffer: `vp.video.unique` + `vp.sort.requested`, Datei bleibt in `work/` bis zur
//!   Ablage durch den Sorter (ab v0.7, Design-Doc 5.6). Über ein Encoding entscheidet erst
//!   [`crate::encode`] nach der Ablage.
//! - Treffer: Qualitätsvergleich mit den Quell-Metadaten des Bestandsvideos (Catalog-Abfrage),
//!   Ordner `work/<id>/` → `duplicates/<id>/` per atomarem `rename`, `vp.video.duplicate_detected`.
//!
//! Idempotenz: Die Entscheidung samt Umschlägen steht im Marker (`decision`), bevor etwas
//! verschoben oder gesendet wird. Wiederholungen senden nur die gespeicherten Umschläge
//! (gleiche Event-IDs → JetStream-Dedupe) und verschieben nie ein zweites Mal.
//! Nichts wird gelöscht oder kodiert. Marker aus der Zeit bis v0.6 (`Decision::Unique`,
//! `ResolutionInfo.encode`) werden gelesen und senden wie bisher `encode.requested`.
//!
//! `vp.job.retry` (`stage: encode`): Bibliotheksvideos (`STORED`/`UNORGANIZED`) werden aus dem
//! Bibliothekspfad erneut kodiert (`encode.scheduled` mit `reason: retry` + `encode.requested`);
//! eine dauerhaft abgelehnte Wiederholung meldet `encode.failed` (`will_retry: false`). Alte
//! `REJECTED`-Videos mit Original in `work/` werden per `sort.requested` neu eingereiht.

use std::path::{Path, PathBuf};

use serde_json::json;
use vp_common::WATCHDOG_REQUESTER;
use vp_common::generated::{
    AnalyzerConfigProfileRule, CatalogVideoGetRequestV1, CatalogVideoGetResponseV1,
    DuplicateResolution, DuplicateResolveV1, EncodeFailedV1, EncodePolicyConfig, EncodeRequestedV1,
    EncodeScheduledV1, EncodeScheduledV1Reason, Envelope, JobRetryV1, JobStage, MatchCandidate,
    MatchCompletedV1, QualityComparison, RejectReason, ServiceName, SortRequestedV1,
    VideoDuplicateDetectedV1, VideoId, VideoRejectedV1, VideoUniqueV1,
};
use vp_common::message::Message;
use vp_common::nats::{EventContext, NatsError, QueryClient, QueryError, Source, build_envelope};
use vp_common::paths::StorageRoot;
use vp_common::probe::{ProbeRunner, Prober};

use crate::encode::{LibraryFile, resolve_profile};
use crate::ingest::marker::{
    Decision, IngestMarker, ResolutionInfo, ResolveRejection, RetryPlan, RetryRejection, Stage,
};
use crate::ingest::{Emit, IngestError};
use crate::quality::{QualityConfig, VideoQuality, compare, quality_from_media};

/// Konfigurationsstand für eine Entscheidung (Snapshot aus Analyzer- und Encoder-Konfiguration).
#[derive(Debug, Clone, Default)]
pub struct DecideConfig {
    pub rules: Vec<AnalyzerConfigProfileRule>,
    pub default_profile: String,
    /// Names of the configured encoder profiles (validates `job.retry.profile`).
    pub profiles: Vec<String>,
    pub quality: QualityConfig,
    /// Automatic (watchdog) retries of an orphaned encode in a row before the analyzer gives up
    /// (`stuck_jobs.watchdog.max_auto_retries`).
    pub max_auto_retries: u32,
    /// Rules deciding after the sort whether a video is encoded (`analyzer.encode_policy`).
    pub encode_policy: EncodePolicyConfig,
}

/// Ergebnis einer Entscheidung.
#[derive(Debug, Clone, PartialEq)]
pub enum DecideOutcome {
    /// `video.unique` und `sort.requested` gesendet (bei alten Markern: `encode.requested`).
    Unique { video_id: String },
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
    /// Datei liegt wieder unter `work/<id>/`, `sort.requested` gesendet (bei alten Markern:
    /// `encode.requested`).
    Requeued {
        video_id: String,
        /// Nur bei `replace`: das ersetzte Bestandsvideo.
        replaces: Option<String>,
    },
    /// `discard`/`defer`: nichts getan (Verwerfen erledigt der Sorter).
    NoAction,
    /// Das Duplikat wurde schon mit einem anderen Command aufgelöst; nichts getan.
    AlreadyResolved,
    /// `replace`/`not_duplicate` cannot be executed: `video.rejected` sent (#248).
    Rejected { video_id: String, detail: String },
}

/// Result of `vp.job.retry`.
#[derive(Debug, Clone, PartialEq)]
pub enum RetryOutcome {
    /// Library video: `encode.scheduled` (`reason: retry`) and `encode.requested.<profile>` sent
    /// (again).
    Requeued { video_id: String, profile: String },
    /// Old `REJECTED` video: `sort.requested` sent (again) for the original in `work/`.
    Resorted { video_id: String },
    /// Other stage than `encode`; not the analyzer's job.
    NotMine,
    /// The catalog reports no retryable state (waiting/running jobs are the encoder's).
    NotApplicable { video_id: String },
    /// Library video: the retry is permanently impossible (or the automatic retries are used
    /// up); `encode.failed` (`will_retry: false`) sent.
    Failed { video_id: String, detail: String },
    /// Old video: the retry is permanently impossible; `video.rejected` sent instead (#248).
    Rejected { video_id: String, detail: String },
}

/// `REJECTED`, or `ENCODE_QUEUED` set by this very command (the catalog projected the retry
/// before the analyzer queried it, #249), or `ENCODING` when the command says the encode is
/// `orphaned` (no encoder works on it any more, #269). `ENCODE_QUEUED` from anything else, and
/// `ENCODING` otherwise, belong to the encoder.
fn retry_applicable(video: &CatalogVideoGetResponseV1, command_id: &str, orphaned: bool) -> bool {
    match video.status.as_str() {
        "REJECTED" => true,
        "ENCODING" => orphaned,
        "ENCODE_QUEUED" => video
            .status_event_id
            .as_ref()
            .is_some_and(|e| e.as_str() == command_id),
        _ => false,
    }
}

/// Library video (`STORED`/`UNORGANIZED`): `encode_status` `FAILED`, `QUEUED` set by this very
/// command (the catalog projected the retry first), or `QUEUED`/`ENCODING` when the command says
/// the encode is `orphaned`.
pub(crate) fn library_retry_applicable(
    video: &CatalogVideoGetResponseV1,
    command_id: &str,
    orphaned: bool,
) -> bool {
    use vp_common::generated::EncodeStatus::{Encoding, Failed, Queued};
    match video.encode_status {
        Some(Failed) => true,
        Some(Queued) => {
            orphaned
                || video
                    .encode_status_event_id
                    .as_ref()
                    .is_some_and(|e| e.as_str() == command_id)
        }
        Some(Encoding) => orphaned,
        _ => false,
    }
}

/// Automatic retries since the last manual one (a manual retry gives a fresh budget).
fn automatic_retries_in_a_row(m: &IngestMarker) -> usize {
    m.retries.iter().rev().take_while(|r| r.automatic).count()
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
            IngestError::Io { .. } | IngestError::Permission(_) | IngestError::Nats(_) => {
                Self::Retry(e.to_string())
            }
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

pub(crate) fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> DecideError + '_ {
    move |e| DecideError::Retry(format!("{}: {e}", path.display()))
}

pub(crate) fn invalid(e: impl std::fmt::Display) -> DecideError {
    DecideError::Permanent(e.to_string())
}

/// Entscheidet nach `vp.match.completed`.
pub struct Decider<E: Emit, Q: QueryClient, P: ProbeRunner> {
    pub(crate) root: StorageRoot,
    pub(crate) emit: E,
    pub(crate) queries: Q,
    pub(crate) prober: Prober<P>,
    pub(crate) source: Source,
    /// Eine Entscheidung nach der anderen.
    pub(crate) serial: tokio::sync::Mutex<()>,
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

    pub(crate) fn dir(&self, area: &str, id: &str) -> PathBuf {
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
                Stage::Created
                | Stage::Moved
                | Stage::Ingested
                | Stage::Probed
                | Stage::Restoring => {
                    return Err(DecideError::Retry(format!(
                        "Ingest von {id} noch nicht abgeschlossen"
                    )));
                }
                Stage::Rejecting | Stage::Rejected => {
                    return Err(DecideError::Permanent(format!("{id} wurde abgewiesen")));
                }
                Stage::EncodeRequested
                | Stage::SortRequested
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
                    Some(Decision::UniqueSort { unique, sort }) => {
                        self.emit.emit::<VideoUniqueV1>(&unique).await?;
                        self.emit.emit::<SortRequestedV1>(&sort).await?;
                        m.stage = Stage::SortRequested;
                        m.save(&dir).map_err(io_err(&dir))?;
                        return Ok(DecideOutcome::Unique { video_id: id });
                    }
                    // Marker written before v0.7: keep the old behaviour.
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
                        return Ok(DecideOutcome::Unique { video_id: id });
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
    /// danach `sort.requested` (bei `replace` mit `replaces_video_id`); über ein Encoding
    /// entscheidet erst [`crate::encode`] nach der Ablage. Der Umschlag steht vor dem Verschieben im Marker, so
    /// erreicht jede Wiederholung desselben Commands denselben Endzustand mit derselben Event-ID.
    ///
    /// A permanent failure of `replace`/`not_duplicate` after the catalog already projected
    /// `SORT_QUEUED` (or, before v0.7, `ENCODE_QUEUED`) is reported as `vp.video.rejected` (#248), so the video does not hang.
    pub async fn on_duplicate_resolve(
        &self,
        env: &Envelope,
        cmd: &DuplicateResolveV1,
        _cfg: &DecideConfig,
    ) -> Result<ResolveOutcome, DecideError> {
        let _serial = self.serial.lock().await;
        let id = cmd.video_id.0.to_string();
        let command_id = env.id.to_string();
        // Redelivery: re-send the stored rejection (same event ID).
        match self.load_marker(&id) {
            Ok((_, m)) => {
                if let Some(r) = m
                    .resolve_rejection
                    .as_ref()
                    .filter(|r| r.command_id == command_id)
                {
                    self.emit.emit::<VideoRejectedV1>(&r.rejected).await?;
                    return Ok(ResolveOutcome::Rejected {
                        video_id: id,
                        detail: reject_detail(&r.rejected),
                    });
                }
            }
            Err(DecideError::Permanent(_)) => {}
            Err(e) => return Err(e),
        }
        let detail = match self.resolve_inner(env, cmd).await {
            Err(DecideError::Permanent(detail))
                if matches!(
                    cmd.action,
                    DuplicateResolution::Replace | DuplicateResolution::NotDuplicate
                ) =>
            {
                detail
            }
            other => return other,
        };
        // The catalog sets SORT_QUEUED (before v0.7: ENCODE_QUEUED) when it sees the sort request
        // and keeps DUPLICATE until then; reject only where that happened (or is about to). Any other status means the video is elsewhere; a reject would be wrong.
        let video = match self
            .queries
            .request(&CatalogVideoGetRequestV1 {
                video_id: cmd.video_id.clone(),
            })
            .await
        {
            Ok(v) => v,
            Err(e) if e.is_not_found() => return Err(DecideError::Permanent(detail)),
            Err(e) => return Err(query_error(&e)),
        };
        if !matches!(
            video.status.as_str(),
            "DUPLICATE" | "SORT_QUEUED" | "ENCODE_QUEUED"
        ) {
            tracing::debug!(video_id = %id, status = video.status.as_str(), "duplicate.resolve failed permanently; catalog status not queued, no reject");
            return Err(DecideError::Permanent(detail));
        }
        let detail = format!("duplicate.resolve abgelehnt: {detail}");
        let loaded = self.load_marker(&id).ok();
        let area = match &loaded {
            Some((dir, _)) if *dir == self.dir("duplicates", &id) => "duplicates",
            _ => "work",
        };
        let rejected = self.command_reject(
            env,
            &cmd.video_id,
            loaded.as_ref().map(|(_, m)| m),
            area,
            &video.original_name,
            &detail,
        )?;
        if let Some((dir, mut m)) = loaded {
            m.resolve_rejection = Some(ResolveRejection {
                command_id,
                rejected: Box::new(rejected.clone()),
            });
            m.save(&dir).map_err(io_err(&dir))?;
        }
        // Without a marker the envelope is not stored: the Core/durable consumer plus the
        // processed-ID store cover redelivery.
        self.emit.emit::<VideoRejectedV1>(&rejected).await?;
        tracing::warn!(video_id = %id, %detail, "duplicate.resolve rejected permanently; video.rejected sent");
        Ok(ResolveOutcome::Rejected {
            video_id: id,
            detail,
        })
    }

    async fn resolve_inner(
        &self,
        env: &Envelope,
        cmd: &DuplicateResolveV1,
    ) -> Result<ResolveOutcome, DecideError> {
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
            let sort_payload: SortRequestedV1 =
                payload(sort_request_data(&m, &probe, replaces.as_deref()))?;
            let sort = build_envelope(&sort_payload, &self.source, &EventContext::caused_by(env))?;
            m.last_event_id = Some(sort.id.to_string());
            m.resolution = Some(ResolutionInfo {
                command_id,
                action: cmd.action.to_string(),
                existing_video_id: cmd.existing_video_id.0.to_string(),
                profile: None,
                encode: None,
                sort: Some(Box::new(sort)),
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
        match (&res.sort, &res.encode, &res.profile) {
            (Some(sort), _, _) => self.emit.emit::<SortRequestedV1>(sort).await?,
            // Marker written before v0.7: the old encode request.
            (None, Some(encode), Some(profile)) => {
                self.emit
                    .emit_to::<EncodeRequestedV1>(profile, encode)
                    .await?;
            }
            _ => return Err(invalid(format!("{id}: Auflösung ohne Umschlag"))),
        }
        if m.stage != Stage::Resolved {
            m.stage = Stage::Resolved;
            m.save(&dir).map_err(io_err(&dir))?;
        }
        Ok(ResolveOutcome::Requeued {
            video_id: id,
            replaces,
        })
    }

    /// Handles `vp.job.retry` with `stage: encode`.
    ///
    /// - Library video (`STORED`/`UNORGANIZED`, `encode_status` `FAILED`, `QUEUED` set by this
    ///   command, or `QUEUED`/`ENCODING` with `orphaned`; watchdog retries are limited by
    ///   `max_auto_retries`): probes the current library file and sends `encode.scheduled`
    ///   (`reason: retry`) + `encode.requested.<profile>` with the library path and
    ///   `source_sha256`. A permanent failure (no marker, file missing, unknown profile, retries
    ///   used up) is reported as `encode.failed` (`will_retry: false`), never `video.rejected`.
    /// - Old video (`REJECTED`, `ENCODE_QUEUED` set by this command, `ENCODING` with `orphaned`)
    ///   whose original still lies in `work/<id>/`: sends `sort.requested` (sort before
    ///   encoding); without the original `video.rejected` as before (#248).
    ///
    /// The envelopes are stored in the marker before sending, so a redelivered command re-sends
    /// the same event IDs (JetStream dedupe, catalog dedupe).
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
        if let Some(m) = marker.as_ref() {
            if let Some(plan) = m.retries.iter().find(|r| r.command_id == command_id) {
                return self.resend_retry(&id, plan).await;
            }
            if let Some(r) = m
                .retry_rejections
                .iter()
                .find(|r| r.command_id == command_id)
            {
                let detail = reject_detail(&r.rejected);
                if r.rejected.type_.as_str() == EncodeFailedV1::TYPE {
                    self.emit.emit::<EncodeFailedV1>(&r.rejected).await?;
                    return Ok(RetryOutcome::Failed {
                        video_id: id,
                        detail,
                    });
                }
                self.emit.emit::<VideoRejectedV1>(&r.rejected).await?;
                return Ok(RetryOutcome::Rejected {
                    video_id: id,
                    detail,
                });
            }
        }
        let video = self
            .queries
            .request(&CatalogVideoGetRequestV1 {
                video_id: cmd.video_id.clone(),
            })
            .await
            .map_err(|e| query_error(&e))?;
        let automatic = cmd.orphaned && cmd.requested_by.as_str() == WATCHDOG_REQUESTER;
        let used = marker.as_ref().map_or(0, automatic_retries_in_a_row);
        let exhausted = automatic && used >= cfg.max_auto_retries as usize;
        let library = matches!(video.status.as_str(), "STORED" | "UNORGANIZED");
        let applicable = if library {
            library_retry_applicable(&video, &command_id, cmd.orphaned)
        } else {
            retry_applicable(&video, &command_id, cmd.orphaned)
        };
        if !applicable {
            tracing::debug!(
                video_id = %id,
                status = video.status.as_str(),
                encode_status = ?video.encode_status,
                status_event_id = ?video.status_event_id.as_ref().map(|e| e.as_str()),
                "job.retry(encode): nothing to retry, ignored"
            );
            return Ok(RetryOutcome::NotApplicable { video_id: id });
        }
        let mut marker = marker;
        if library {
            let detail = if exhausted {
                (
                    "AUTO_RETRIES_EXHAUSTED",
                    format!(
                        "Encode verwaist (kein Fortschritt); {used} automatische Wiederholungen ausgeschöpft"
                    ),
                )
            } else {
                match self
                    .retry_library(env, cmd, cfg, &video, &work, &mut marker, automatic)
                    .await
                {
                    Err(DecideError::Permanent(detail)) => {
                        ("RETRY_REJECTED", format!("job.retry abgelehnt: {detail}"))
                    }
                    other => return other,
                }
            };
            return self
                .fail_library_retry(env, cmd, cfg, &video, &work, &mut marker, detail)
                .await;
        }
        let detail = if exhausted {
            format!(
                "Encode verwaist (kein Fortschritt); {used} automatische Wiederholungen ausgeschöpft"
            )
        } else {
            match self
                .resort_original(env, &work, &mut marker, &command_id, automatic)
                .await
            {
                Err(DecideError::Permanent(detail)) => format!("job.retry abgelehnt: {detail}"),
                other => return other,
            }
        };
        let rejected = self.command_reject(
            env,
            &cmd.video_id,
            marker.as_ref(),
            "work",
            &video.original_name,
            &detail,
        )?;
        if let Some(m) = marker.as_mut() {
            m.retry_rejections.push(RetryRejection {
                command_id,
                rejected: Box::new(rejected.clone()),
            });
            m.save(&work).map_err(io_err(&work))?;
        }
        // Without a marker the envelope is not stored: the Core subscription (at most once)
        // plus the processed-ID store cover redelivery.
        self.emit.emit::<VideoRejectedV1>(&rejected).await?;
        tracing::warn!(video_id = %id, %detail, "job.retry(encode) rejected permanently; video.rejected sent");
        Ok(RetryOutcome::Rejected {
            video_id: id,
            detail,
        })
    }

    /// Sends the stored envelopes of a retry again (same event IDs).
    async fn resend_retry(&self, id: &str, plan: &RetryPlan) -> Result<RetryOutcome, DecideError> {
        match &plan.profile {
            Some(profile) => {
                if let Some(scheduled) = &plan.scheduled {
                    self.emit.emit::<EncodeScheduledV1>(scheduled).await?;
                }
                self.emit
                    .emit_to::<EncodeRequestedV1>(profile, &plan.request)
                    .await?;
                Ok(RetryOutcome::Requeued {
                    video_id: id.to_owned(),
                    profile: profile.clone(),
                })
            }
            None => {
                self.emit.emit::<SortRequestedV1>(&plan.request).await?;
                Ok(RetryOutcome::Resorted {
                    video_id: id.to_owned(),
                })
            }
        }
    }

    /// Library video: builds the retry from the current library file, stores it in the marker
    /// and sends it. `Permanent` errors become `encode.failed` in the caller.
    #[allow(clippy::too_many_arguments)]
    async fn retry_library(
        &self,
        env: &Envelope,
        cmd: &JobRetryV1,
        cfg: &DecideConfig,
        video: &CatalogVideoGetResponseV1,
        work: &Path,
        marker: &mut Option<IngestMarker>,
        automatic: bool,
    ) -> Result<RetryOutcome, DecideError> {
        let id = cmd.video_id.0.to_string();
        let Some(m) = marker.as_mut() else {
            tracing::warn!(video_id = %id, "job.retry(encode): no ingest marker under work/");
            return Err(invalid(format!("{id}: kein Arbeitsordner unter work/")));
        };
        let file = LibraryFile::of(video)?;
        let probe = self.library_probe(&file).await?;
        let profile = resolve_profile(cmd.profile.as_ref(), &probe, cfg).inspect_err(|e| {
            tracing::error!(video_id = %id, error = %e, "job.retry(encode): profile refused");
        })?;
        let (scheduled, request) = self.library_plan(
            env,
            m,
            &file,
            &probe,
            &profile,
            EncodeScheduledV1Reason::Retry,
            Some(cmd.requested_by.as_str()),
        )?;
        m.last_event_id = Some(request.id.to_string());
        m.last_scheduled_event_id = Some(scheduled.id.to_string());
        m.retries.push(RetryPlan {
            command_id: env.id.to_string(),
            profile: Some(profile.clone()),
            request: request.clone(),
            scheduled: Some(scheduled.clone()),
            automatic,
        });
        m.save(work).map_err(io_err(work))?;
        self.emit.emit::<EncodeScheduledV1>(&scheduled).await?;
        self.emit
            .emit_to::<EncodeRequestedV1>(&profile, &request)
            .await?;
        Ok(RetryOutcome::Requeued {
            video_id: id,
            profile,
        })
    }

    /// Stores and sends `encode.failed` (`will_retry: false`) for a refused library retry.
    #[allow(clippy::too_many_arguments)]
    async fn fail_library_retry(
        &self,
        env: &Envelope,
        cmd: &JobRetryV1,
        cfg: &DecideConfig,
        video: &CatalogVideoGetResponseV1,
        work: &Path,
        marker: &mut Option<IngestMarker>,
        (error, detail): (&str, String),
    ) -> Result<RetryOutcome, DecideError> {
        let profile = failed_profile(cmd.profile.as_ref(), video, cfg);
        let attempt = marker.as_ref().map_or(0, |m| m.retries.len()) + 1;
        let failed = self.encode_failed(env, &cmd.video_id, &profile, attempt, error, &detail)?;
        if let Some(m) = marker.as_mut() {
            m.retry_rejections.push(RetryRejection {
                command_id: env.id.to_string(),
                rejected: Box::new(failed.clone()),
            });
            m.save(work).map_err(io_err(work))?;
        }
        // Without a marker the envelope is not stored: the Core subscription (at most once)
        // plus the processed-ID store cover redelivery.
        self.emit.emit::<EncodeFailedV1>(&failed).await?;
        let id = cmd.video_id.0.to_string();
        tracing::warn!(video_id = %id, %error, %detail, "job.retry(encode) refused; encode.failed sent");
        Ok(RetryOutcome::Failed {
            video_id: id,
            detail,
        })
    }

    /// Old `REJECTED` video: puts the original in `work/<id>/` through the sort again (the
    /// encode decision follows after the sort). `Permanent` errors are turned into
    /// `video.rejected` by the caller.
    async fn resort_original(
        &self,
        env: &Envelope,
        work: &Path,
        marker: &mut Option<IngestMarker>,
        command_id: &str,
        automatic: bool,
    ) -> Result<RetryOutcome, DecideError> {
        let Some(m) = marker.as_mut() else {
            tracing::warn!("job.retry(encode): no ingest marker under work/");
            return Err(invalid("kein Arbeitsordner unter work/".to_owned()));
        };
        let id = m.video_id.clone();
        if !work.join(m.file_name()).exists() {
            tracing::warn!(video_id = %id, "job.retry(encode): original missing");
            return Err(invalid(format!("{id}: Original fehlt in work/")));
        }
        let file = work.join(m.file_name());
        let probe = self.probe_of(m, &file).await?;
        let replaces = m
            .resolution
            .as_ref()
            .filter(|r| r.action == "replace")
            .map(|r| r.existing_video_id.clone());
        let sort_payload: SortRequestedV1 =
            payload(sort_request_data(m, &probe, replaces.as_deref()))?;
        let sort = build_envelope(&sort_payload, &self.source, &EventContext::caused_by(env))?;
        m.last_event_id = Some(sort.id.to_string());
        m.retries.push(RetryPlan {
            command_id: command_id.to_owned(),
            profile: None,
            request: Box::new(sort.clone()),
            scheduled: None,
            automatic,
        });
        m.save(work).map_err(io_err(work))?;
        self.emit.emit::<SortRequestedV1>(&sort).await?;
        Ok(RetryOutcome::Resorted { video_id: id })
    }

    /// `vp.video.rejected` (`ENCODE_FAILED`, service analyzer) for a permanently refused command.
    /// The reason code is an approximation (the cause lies before the encoder); `detail` says
    /// what happened. `path` points at the marker's folder file, else at `work/<id>`.
    fn command_reject(
        &self,
        env: &Envelope,
        video_id: &VideoId,
        m: Option<&IngestMarker>,
        area: &str,
        catalog_name: &str,
        detail: &str,
    ) -> Result<Envelope, DecideError> {
        let id = video_id.0.to_string();
        let path = match m {
            Some(m) => format!("{area}/{}/{}", m.video_id, m.file_name()),
            None => format!("{area}/{id}"),
        };
        let payload: VideoRejectedV1 = payload(json!({
            "video_id": id,
            "reason": RejectReason::EncodeFailed,
            "detail": detail,
            "service": ServiceName::Analyzer,
            "original_name": m.map_or(catalog_name, |m| m.original_name.as_str()),
            "inbox_relpath": m.and_then(|m| m.inbox_relpath.as_deref()),
            "path": path,
        }))?;
        Ok(build_envelope(
            &payload,
            &self.source,
            &EventContext::caused_by(env),
        )?)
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
            return self.unique_decision(m, &ev.video_id, &probe, ctx);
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

    /// No match: `video.unique` (without a profile; encoding is decided after the sort) and
    /// `sort.requested` for the original in `work/<id>/` (design doc 5.6).
    fn unique_decision(
        &self,
        m: &mut IngestMarker,
        video_id: &VideoId,
        probe: &vp_common::probe::ProbeInfo,
        ctx: EventContext,
    ) -> Result<Decision, DecideError> {
        let unique_payload = VideoUniqueV1 {
            video_id: video_id.clone(),
            encode_profile: None,
        };
        let unique = build_envelope(&unique_payload, &self.source, &ctx)?;
        let mut sort_ctx = ctx;
        sort_ctx.causation_id = Some(unique.id.clone());
        let sort_payload: SortRequestedV1 = payload(json!({
            "video_id": m.video_id,
            "path": format!("work/{}/{}", m.video_id, m.file_name()),
            "original_name": m.original_name,
            "inbox_relpath": m.inbox_relpath,
            "source_probe": probe,
            "sha256": m.sha256,
        }))?;
        let sort = build_envelope(&sort_payload, &self.source, &sort_ctx)?;
        m.last_event_id = Some(sort.id.to_string());
        Ok(Decision::UniqueSort {
            unique: Box::new(unique),
            sort: Box::new(sort),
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

/// Payload of `sort.requested` for the original in `work/<id>/`.
fn sort_request_data(
    m: &IngestMarker,
    probe: &vp_common::probe::ProbeInfo,
    replaces: Option<&str>,
) -> serde_json::Value {
    let mut data = json!({
        "video_id": m.video_id,
        "path": format!("work/{}/{}", m.video_id, m.file_name()),
        "original_name": m.original_name,
        "inbox_relpath": m.inbox_relpath,
        "source_probe": probe,
        "sha256": m.sha256,
    });
    if let Some(r) = replaces {
        data["replaces_video_id"] = json!(r);
    }
    data
}

/// Profile named in `encode.failed`: the command's (if configured), else the catalog's, else
/// the default.
pub(crate) fn failed_profile(
    cmd_profile: Option<&vp_common::generated::EncodeProfile>,
    video: &CatalogVideoGetResponseV1,
    cfg: &DecideConfig,
) -> String {
    cmd_profile
        .map(|p| (**p).clone())
        .filter(|p| cfg.profiles.iter().any(|n| n == p))
        .or_else(|| video.encode_profile.as_ref().map(|p| (**p).clone()))
        .unwrap_or_else(|| cfg.default_profile.clone())
}

pub(crate) fn query_error(e: &QueryError) -> DecideError {
    if e.is_retryable() {
        DecideError::Retry(e.to_string())
    } else {
        DecideError::Permanent(e.to_string())
    }
}

fn reject_detail(e: &Envelope) -> String {
    e.data
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn payload<M: Message>(value: serde_json::Value) -> Result<M, DecideError> {
    serde_json::from_value(value).map_err(|e| invalid(format!("{}: {e}", M::TYPE)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(encode_status: Option<&str>, event_id: Option<&str>) -> CatalogVideoGetResponseV1 {
        let mut v = serde_json::json!({
            "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V", "status": "STORED", "original_name": "a.mkv",
            "origin": "manual", "sha256_original": "a".repeat(64),
            "source": { "audio_codecs": [] }
        });
        if let Some(s) = encode_status {
            v["encode_status"] = serde_json::json!(s);
        }
        if let Some(e) = event_id {
            v["encode_status_event_id"] = serde_json::json!(e);
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn library_retry_applicable_table() {
        let own = "01JD7W3K5Q8Z9X2M4N6P8R0A00";
        let foreign = "01JD7W3K5Q8Z9X2M4N6P8R0B00";
        let cases = [
            // (status, event id, orphaned, applicable)
            (None, None, false, false),
            (Some("NONE"), None, true, false),
            (Some("DONE"), None, true, false),
            (Some("SKIPPED"), None, true, false),
            (Some("EXCLUDED"), None, true, false),
            (Some("FAILED"), None, false, true),
            (Some("FAILED"), Some(foreign), true, true),
            (Some("QUEUED"), Some(own), false, true),
            (Some("QUEUED"), Some(foreign), false, false),
            (Some("QUEUED"), None, false, false),
            (Some("QUEUED"), Some(foreign), true, true),
            (Some("ENCODING"), Some(own), false, false),
            (Some("ENCODING"), None, false, false),
            (Some("ENCODING"), None, true, true),
        ];
        for (status, event_id, orphaned, expected) in cases {
            assert_eq!(
                library_retry_applicable(&video(status, event_id), own, orphaned),
                expected,
                "{status:?} {event_id:?} orphaned={orphaned}"
            );
        }
    }
}
