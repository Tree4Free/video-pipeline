//! Encode decision after the sort (`vp.sort.completed` / `vp.sort.unorganized`, design doc
//! 5.6, 6.8): the analyzer decides once per video whether the stored library file is encoded.
//!
//! - Rules met (`encode_policy`): `vp.encode.scheduled` (`reason: rule`) +
//!   `vp.encode.requested.<profile>` with the library path and `source_sha256`.
//! - Rules not met: nothing is sent; `encode_status` stays `NONE` and the user can still pick
//!   the video manually (`vp.encode.select`, see [`crate::select`]).
//! - Excluded by the user or already queued manually: nothing is scheduled by the rules.
//!
//! The helpers at the bottom (library file, profile choice, `encode.scheduled` +
//! `encode.requested`, `encode.failed`) are shared with the manual selection and the retry of
//! library videos (`crate::select`, `crate::decide`).
//!
//! Idempotency: the decision including the finished envelopes is stored in the marker
//! `work/<id>/ingest.json` before anything is sent. A redelivery of the same sort event re-sends
//! the stored envelopes (same event IDs); any later sort event (manual assignment, retry)
//! changes nothing.

use serde_json::json;
use vp_common::generated::{
    CatalogVideoGetResponseV1, EncodeFailedV1, EncodeProfile, EncodeRequestedV1, EncodeScheduledV1,
    EncodeScheduledV1Reason, Envelope, LogicalPath, SortCompletedV1, SortUnorganizedV1, VideoId,
};
use vp_common::nats::{EventContext, QueryClient, build_envelope};
use vp_common::probe::{ProbeInfo, ProbeRunner};

use crate::decide::{DecideConfig, DecideError, Decider, invalid, io_err, payload};
use crate::encode_policy::{PolicyVerdict, evaluate};
use crate::ingest::Emit;
use crate::ingest::marker::{
    Decision, EncodeDecision, EncodeVerdict, IngestMarker, SelectionOutcome,
};
use crate::profile::select_profile;

/// What the analyzer needs from `sort.completed` / `sort.unorganized`.
#[derive(Debug, Clone)]
pub struct Sorted {
    pub video_id: VideoId,
    /// Library path of the stored file.
    pub path: LogicalPath,
    /// SHA-256 of the stored file; `None` for a sort before v0.7.
    pub sha256: Option<String>,
    /// Probe of the stored file; `None` for a sort before v0.7.
    pub probe: Option<ProbeInfo>,
}

fn convert_probe(result: &Option<vp_common::generated::ProbeInfo>) -> Option<ProbeInfo> {
    let value = serde_json::to_value(result.as_ref()?).ok()?;
    match serde_json::from_value(value) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "probe of the stored file not readable; using the ingest probe");
            None
        }
    }
}

impl From<&SortCompletedV1> for Sorted {
    fn from(ev: &SortCompletedV1) -> Self {
        Self {
            video_id: ev.video_id.clone(),
            path: ev.path.clone(),
            sha256: ev.sha256.as_ref().map(|s| (**s).clone()),
            probe: convert_probe(&ev.result),
        }
    }
}

impl From<&SortUnorganizedV1> for Sorted {
    fn from(ev: &SortUnorganizedV1) -> Self {
        Self {
            video_id: ev.video_id.clone(),
            path: ev.path.clone(),
            sha256: ev.sha256.as_ref().map(|s| (**s).clone()),
            probe: convert_probe(&ev.result),
        }
    }
}

/// Result of [`Decider::on_sorted`].
#[derive(Debug, Clone, PartialEq)]
pub enum EncodeOutcome {
    /// `encode.scheduled` and `encode.requested.<profile>` sent (again).
    Scheduled { video_id: String, profile: String },
    /// Rules not met; nothing sent.
    NotScheduled { video_id: String, reason: String },
    /// The video was decided on an earlier sort event; nothing done.
    AlreadyDecided { video_id: String },
    /// Sorted before v0.7 (no `sha256`) or ingested with the old flow: the video is already
    /// encoded or queued; nothing done.
    Legacy { video_id: String },
    /// The user excluded the video after the decision; the stored request is not sent again.
    Excluded { video_id: String },
}

impl<E: Emit, Q: QueryClient, P: ProbeRunner> Decider<E, Q, P> {
    /// Handles `vp.sort.completed` / `vp.sort.unorganized`; `env` is the event's envelope.
    pub async fn on_sorted(
        &self,
        env: &Envelope,
        s: &Sorted,
        cfg: &DecideConfig,
    ) -> Result<EncodeOutcome, DecideError> {
        let _serial = self.serial.lock().await;
        let id = s.video_id.0.to_string();
        let Some(sha256) = s.sha256.as_deref() else {
            tracing::debug!(video_id = %id, "sort event without sha256 (before v0.7); no encode decision");
            return Ok(EncodeOutcome::Legacy { video_id: id });
        };
        let dir = self.dir("work", &id);
        let mut m = match IngestMarker::load(&dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(DecideError::Permanent(format!(
                    "{id}: kein Arbeitsordner unter work/ für die Encode-Entscheidung"
                )));
            }
            Err(e) => return Err(io_err(&dir)(e)),
        };
        let event_id = env.id.to_string();
        if let Some(d) = &m.encode_decision {
            if d.cause_event_id != event_id {
                tracing::debug!(video_id = %id, "encode already decided; later sort event ignored");
                return Ok(EncodeOutcome::AlreadyDecided { video_id: id });
            }
            // Redelivery of the deciding event: send what was stored (same event IDs), unless
            // the user excluded the video in the meantime.
            if m.encode_excluded.is_some() && matches!(d.verdict, EncodeVerdict::Scheduled { .. }) {
                return Ok(EncodeOutcome::Excluded { video_id: id });
            }
            return self.send_decision(&id, d.clone()).await;
        }
        // A video of the old flow that was put through the sort again by `job.retry` (#338) is
        // decided like any other.
        let resorted = m.retries.iter().any(|r| r.profile.is_none());
        if !resorted
            && (m.resolution.as_ref().is_some_and(|r| r.sort.is_none())
                || matches!(m.decision, Some(Decision::Unique { .. })))
        {
            tracing::debug!(video_id = %id, "marker from before v0.7; no encode decision");
            return Ok(EncodeOutcome::Legacy { video_id: id });
        }
        let probe = match (&s.probe, &m.probe) {
            (Some(p), _) | (None, Some(p)) => p.clone(),
            (None, None) => {
                return Err(invalid(format!(
                    "{id}: keine Probe für die Encode-Entscheidung"
                )));
            }
        };
        let verdict = if m.encode_excluded.is_some() {
            tracing::info!(video_id = %id, "video excluded by the user; not encoded by the rules");
            EncodeVerdict::NotScheduled {
                reason: "excluded by user".into(),
            }
        } else if m
            .selections
            .iter()
            .any(|r| matches!(r.outcome, SelectionOutcome::Scheduled { .. }))
        {
            tracing::info!(video_id = %id, "video already queued manually; no rule decision");
            EncodeVerdict::NotScheduled {
                reason: "already queued manually".into(),
            }
        } else {
            match evaluate(&cfg.encode_policy, &probe) {
                PolicyVerdict::Skip(reason) => {
                    tracing::info!(video_id = %id, %reason, "video not encoded automatically");
                    EncodeVerdict::NotScheduled {
                        reason: reason.to_string(),
                    }
                }
                PolicyVerdict::Encode => {
                    let profile = resolve_profile(None, &probe, cfg)?;
                    let file = LibraryFile {
                        path: s.path.clone(),
                        sha256: sha256.to_owned(),
                    };
                    let (scheduled, request) = self.library_plan(
                        env,
                        &m,
                        &file,
                        &probe,
                        &profile,
                        EncodeScheduledV1Reason::Rule,
                        None,
                    )?;
                    m.last_scheduled_event_id = Some(scheduled.id.to_string());
                    EncodeVerdict::Scheduled {
                        profile,
                        scheduled,
                        request,
                    }
                }
            }
        };
        if let EncodeVerdict::Scheduled { request, .. } = &verdict {
            m.last_event_id = Some(request.id.to_string());
        }
        let decision = EncodeDecision {
            cause_event_id: event_id,
            verdict,
        };
        m.encode_decision = Some(decision.clone());
        m.save(&dir).map_err(io_err(&dir))?;
        self.send_decision(&id, decision).await
    }

    /// Builds `encode.scheduled` (caused by `cause`) and the `encode.requested` it leads to for
    /// the library file. Nothing is stored or sent.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn library_plan(
        &self,
        cause: &Envelope,
        m: &IngestMarker,
        file: &LibraryFile,
        probe: &ProbeInfo,
        profile: &str,
        reason: EncodeScheduledV1Reason,
        requested_by: Option<&str>,
    ) -> Result<(Box<Envelope>, Box<Envelope>), DecideError> {
        let encode_profile = EncodeProfile::try_from(profile)
            .map_err(|e| invalid(format!("ungültiges Profil {profile:?}: {e}")))?;
        let video_id: VideoId = payload_id(&m.video_id)?;
        let mut ctx = EventContext::for_video(&video_id);
        ctx.causation_id = Some(cause.id.clone());
        let mut data = json!({
            "video_id": m.video_id,
            "profile": encode_profile,
            "reason": reason,
            "path": &*file.path,
        });
        if let Some(u) = requested_by {
            data["requested_by"] = json!(u);
        }
        let scheduled_payload: EncodeScheduledV1 = payload(data)?;
        let scheduled = build_envelope(&scheduled_payload, &self.source, &ctx)?;
        ctx.causation_id = Some(scheduled.id.clone());
        let request_payload: EncodeRequestedV1 = payload(json!({
            "video_id": m.video_id,
            "profile": encode_profile,
            "path": &*file.path,
            "original_name": m.original_name,
            "inbox_relpath": m.inbox_relpath,
            "source_probe": probe,
            "source_sha256": file.sha256,
        }))?;
        let request = build_envelope(&request_payload, &self.source, &ctx)?;
        Ok((Box::new(scheduled), Box::new(request)))
    }

    /// Probes the current library file (after `library.reencoded`/`library.moved` the probe from
    /// the sort is stale).
    pub(crate) async fn library_probe(&self, file: &LibraryFile) -> Result<ProbeInfo, DecideError> {
        let physical = self.root.to_physical(&file.path).map_err(invalid)?;
        if !physical.exists() {
            return Err(DecideError::Permanent(format!(
                "Bibliotheksdatei {} fehlt",
                *file.path
            )));
        }
        self.prober
            .probe(&physical)
            .await
            .map_err(|e| DecideError::Retry(format!("Probe fehlgeschlagen: {e}")))
    }

    /// `vp.encode.failed` with `will_retry: false`, built by the analyzer (a permanently refused
    /// selection or retry). `error` is a fixed code (`SELECT_REJECTED`, `RETRY_REJECTED`,
    /// `AUTO_RETRIES_EXHAUSTED`), `detail` the text for the user.
    pub(crate) fn encode_failed(
        &self,
        cause: &Envelope,
        video_id: &VideoId,
        profile: &str,
        attempt: usize,
        error: &str,
        detail: &str,
    ) -> Result<Envelope, DecideError> {
        let payload: EncodeFailedV1 = payload(json!({
            "video_id": video_id,
            "profile": profile,
            "attempt": attempt.max(1),
            "error": error,
            "detail": detail,
            "will_retry": false,
        }))?;
        Ok(build_envelope(
            &payload,
            &self.source,
            &EventContext::caused_by(cause),
        )?)
    }

    async fn send_decision(
        &self,
        id: &str,
        decision: EncodeDecision,
    ) -> Result<EncodeOutcome, DecideError> {
        match decision.verdict {
            EncodeVerdict::NotScheduled { reason } => Ok(EncodeOutcome::NotScheduled {
                video_id: id.to_owned(),
                reason,
            }),
            EncodeVerdict::Scheduled {
                profile,
                scheduled,
                request,
            } => {
                self.emit.emit::<EncodeScheduledV1>(&scheduled).await?;
                self.emit
                    .emit_to::<EncodeRequestedV1>(&profile, &request)
                    .await?;
                Ok(EncodeOutcome::Scheduled {
                    video_id: id.to_owned(),
                    profile,
                })
            }
        }
    }
}

/// The stored library file of a video: path and SHA-256 as the catalog reports them.
#[derive(Debug, Clone)]
pub(crate) struct LibraryFile {
    pub path: LogicalPath,
    pub sha256: String,
}

impl LibraryFile {
    pub(crate) fn of(video: &CatalogVideoGetResponseV1) -> Result<Self, DecideError> {
        match (&video.stored_path, &video.sha256_stored) {
            (Some(path), Some(sha)) => Ok(Self {
                path: path.clone(),
                sha256: (**sha).clone(),
            }),
            _ => Err(DecideError::Permanent(
                "kein Bibliothekspfad im Catalog".into(),
            )),
        }
    }
}

/// The profile of a manual command (must be configured) or the one the profile rules pick.
pub(crate) fn resolve_profile(
    cmd_profile: Option<&EncodeProfile>,
    probe: &ProbeInfo,
    cfg: &DecideConfig,
) -> Result<String, DecideError> {
    match cmd_profile {
        Some(p) => {
            let name: &str = p;
            if cfg.profiles.iter().any(|n| n == name) {
                Ok(name.to_owned())
            } else {
                Err(invalid(format!("unbekanntes Profil {name}")))
            }
        }
        None => Ok(select_profile(probe, &cfg.rules, &cfg.default_profile)),
    }
}

/// The catalog has projected the `encode.scheduled` the analyzer built last (or none was built),
/// so its `encode_status` is current. Before that a second job must not be started.
pub(crate) fn catalog_caught_up(video: &CatalogVideoGetResponseV1, m: &IngestMarker) -> bool {
    match (&m.last_scheduled_event_id, &video.encode_status_event_id) {
        (Some(sent), Some(seen)) => seen.as_str() >= sent.as_str(),
        _ => true,
    }
}

fn payload_id(id: &str) -> Result<VideoId, DecideError> {
    id.parse()
        .map_err(|e| invalid(format!("video_id {id}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(event_id: Option<&str>) -> CatalogVideoGetResponseV1 {
        let mut v = json!({
            "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V", "status": "STORED", "original_name": "a.mkv",
            "origin": "manual", "sha256_original": "a".repeat(64),
            "source": { "audio_codecs": [] }
        });
        if let Some(e) = event_id {
            v["encode_status_event_id"] = json!(e);
        }
        serde_json::from_value(v).unwrap()
    }

    fn marker(sent: Option<&str>) -> IngestMarker {
        let mut m: IngestMarker = serde_json::from_value(json!({
            "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V", "original_name": "a.mkv",
            "original_ext": "mkv", "inbox_relpath": null, "origin": "manual",
            "origin_ref": null, "source_event_id": null, "source_path": "inbox/a.mkv",
            "stage": "done", "pending": null, "reject": null, "sha256": null,
            "size_bytes": null, "duration_s": null, "last_event_id": null
        }))
        .unwrap();
        m.last_scheduled_event_id = sent.map(str::to_owned);
        m
    }

    #[test]
    fn catalog_caught_up_compares_event_ids() {
        let old = "01JD7W3K5Q8Z9X2M4N6P8R0A00";
        let new = "01JD7W3K5Q8Z9X2M4N6P8R0B00";
        assert!(catalog_caught_up(&video(None), &marker(None)));
        assert!(catalog_caught_up(&video(None), &marker(Some(new))));
        assert!(catalog_caught_up(&video(Some(old)), &marker(None)));
        assert!(!catalog_caught_up(&video(Some(old)), &marker(Some(new))));
        assert!(catalog_caught_up(&video(Some(new)), &marker(Some(new))));
        assert!(catalog_caught_up(&video(Some(new)), &marker(Some(old))));
    }
}
