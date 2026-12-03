//! Encode decision after the sort (`vp.sort.completed` / `vp.sort.unorganized`, design doc
//! 5.6, 6.8): the analyzer decides once per video whether the stored library file is encoded.
//!
//! - Rules met (`encode_policy`): `vp.encode.scheduled` (`reason: rule`) +
//!   `vp.encode.requested.<profile>` with the library path and `source_sha256`.
//! - Rules not met: nothing is sent; `encode_status` stays `NONE` and the user can still pick
//!   the video manually (#338).
//!
//! Idempotency: the decision including the finished envelopes is stored in the marker
//! `work/<id>/ingest.json` before anything is sent. A redelivery of the same sort event re-sends
//! the stored envelopes (same event IDs); any later sort event (manual assignment, retry)
//! changes nothing.

use serde_json::json;
use vp_common::generated::{
    EncodeProfile, EncodeRequestedV1, EncodeScheduledV1, Envelope, LogicalPath, SortCompletedV1,
    SortUnorganizedV1, VideoId,
};
use vp_common::nats::{EventContext, QueryClient, build_envelope};
use vp_common::probe::{ProbeInfo, ProbeRunner};

use crate::decide::{DecideConfig, DecideError, Decider, invalid, io_err, payload};
use crate::encode_policy::{PolicyVerdict, evaluate};
use crate::ingest::Emit;
use crate::ingest::marker::{Decision, EncodeDecision, EncodeVerdict, IngestMarker};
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
            // Redelivery of the deciding event: send what was stored (same event IDs).
            return self.send_decision(&id, d.clone()).await;
        }
        if m.resolution.as_ref().is_some_and(|r| r.sort.is_none())
            || matches!(m.decision, Some(Decision::Unique { .. }))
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
        let verdict = match evaluate(&cfg.encode_policy, &probe) {
            PolicyVerdict::Skip(reason) => {
                tracing::info!(video_id = %id, %reason, "video not encoded automatically");
                EncodeVerdict::NotScheduled {
                    reason: reason.to_string(),
                }
            }
            PolicyVerdict::Encode => self.build_request(env, &m, s, sha256, &probe, cfg)?,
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

    fn build_request(
        &self,
        env: &Envelope,
        m: &IngestMarker,
        s: &Sorted,
        sha256: &str,
        probe: &ProbeInfo,
        cfg: &DecideConfig,
    ) -> Result<EncodeVerdict, DecideError> {
        let profile = select_profile(probe, &cfg.rules, &cfg.default_profile);
        let encode_profile = EncodeProfile::try_from(profile.as_str())
            .map_err(|e| invalid(format!("ungültiges Profil {profile:?}: {e}")))?;
        let mut ctx = EventContext::for_video(&s.video_id);
        ctx.causation_id = Some(env.id.clone());
        let scheduled_payload: EncodeScheduledV1 = payload(json!({
            "video_id": m.video_id,
            "profile": encode_profile,
            "reason": "rule",
            "path": &*s.path,
        }))?;
        let scheduled = build_envelope(&scheduled_payload, &self.source, &ctx)?;
        ctx.causation_id = Some(scheduled.id.clone());
        let request_payload: EncodeRequestedV1 = payload(json!({
            "video_id": m.video_id,
            "profile": encode_profile,
            "path": &*s.path,
            "original_name": m.original_name,
            "inbox_relpath": m.inbox_relpath,
            "source_probe": probe,
            "source_sha256": sha256,
        }))?;
        let request = build_envelope(&request_payload, &self.source, &ctx)?;
        Ok(EncodeVerdict::Scheduled {
            profile,
            scheduled: Box::new(scheduled),
            request: Box::new(request),
        })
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
