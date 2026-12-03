//! Manual encode selection (`vp.encode.select`, design doc 6.8, #338): the user queues, excludes
//! or re-includes a video of the library.
//!
//! - `queue`: probes the current library file, picks the profile (the command's or the profile
//!   rules) and sends `encode.scheduled` (`reason: manual`, `requested_by`) +
//!   `encode.requested.<profile>`; lifts an exclusion. Nothing is sent while a job is queued or
//!   running, or while the catalog has not yet adopted the `encode.scheduled` sent last.
//! - `exclude`: stores the exclusion and sets `last_event_id` to the command ID, so an encode
//!   job still waiting in `VP_ENCODE` is superseded and acknowledged by the encoder without
//!   events; a queued or running job additionally gets `vp.job.cancel`. A job that finishes
//!   between the catalog query and the cancel can still end up `DONE`; accepted.
//! - `include`: lifts the exclusion and checks the encode rules again, but only for a video that
//!   was never encoded and whose sort decision already fell (before that
//!   [`Decider::on_sorted`] decides).
//!
//! Idempotency: every handled command is stored in the marker `work/<id>/ingest.json`
//! (`selections`) together with the finished envelopes before anything is sent; a redelivery
//! re-sends them (same event IDs) and decides nothing new. A permanent refusal is reported as
//! `encode.failed` (`will_retry: false`, error `SELECT_REJECTED`). Without a marker nothing can
//! be stored: `queue` fails, `exclude` only cancels.

use std::path::Path;

use serde_json::json;
use vp_common::generated::{
    CatalogVideoGetRequestV1, CatalogVideoGetResponseV1, EncodeFailedV1, EncodeRequestedV1,
    EncodeScheduledV1, EncodeScheduledV1Reason, EncodeSelectV1, EncodeSelectV1Action, EncodeStatus,
    Envelope, JobCancelV1,
};
use vp_common::nats::{EventContext, QueryClient, build_envelope};
use vp_common::probe::ProbeRunner;

use crate::decide::{
    DecideConfig, DecideError, Decider, failed_profile, io_err, payload, query_error,
};
use crate::encode::{LibraryFile, catalog_caught_up, resolve_profile};
use crate::encode_policy::{PolicyVerdict, evaluate};
use crate::ingest::Emit;
use crate::ingest::marker::{EncodeVerdict, IngestMarker, SelectionOutcome, SelectionRecord};

/// Result of [`Decider::on_encode_select`].
#[derive(Debug, Clone, PartialEq)]
pub enum SelectOutcome {
    /// `encode.scheduled` + `encode.requested.<profile>` sent (again).
    Scheduled { video_id: String, profile: String },
    /// Exclusion stored; `cancelled` says whether `vp.job.cancel` was sent.
    Excluded { video_id: String, cancelled: bool },
    /// Exclusion lifted; `scheduled` is the profile if the rules scheduled an encode.
    Included {
        video_id: String,
        scheduled: Option<String>,
    },
    /// Nothing to do (not in the library, job already active, ...); nothing sent.
    NotApplicable { video_id: String, reason: String },
    /// Permanently refused; `encode.failed` (`will_retry: false`) sent.
    Failed { video_id: String, detail: String },
}

impl<E: Emit, Q: QueryClient, P: ProbeRunner> Decider<E, Q, P> {
    /// Handles `vp.encode.select`; `env` is the command's envelope.
    pub async fn on_encode_select(
        &self,
        env: &Envelope,
        cmd: &EncodeSelectV1,
        cfg: &DecideConfig,
    ) -> Result<SelectOutcome, DecideError> {
        let _serial = self.serial.lock().await;
        let id = cmd.video_id.0.to_string();
        let command_id = env.id.to_string();
        let work = self.dir("work", &id);
        let mut marker = match IngestMarker::load(&work) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io_err(&work)(e)),
        };
        // Redelivery: the first delivery stored what it decided.
        if let Some(rec) = marker
            .as_ref()
            .and_then(|m| m.selections.iter().find(|r| r.command_id == command_id))
        {
            return self.resend_selection(&id, rec).await;
        }
        let video = self
            .queries
            .request(&CatalogVideoGetRequestV1 {
                video_id: cmd.video_id.clone(),
            })
            .await
            .map_err(|e| query_error(&e))?;
        if !matches!(video.status.as_str(), "STORED" | "UNORGANIZED") {
            tracing::debug!(video_id = %id, status = video.status.as_str(), "encode.select: video not in the library, ignored");
            return Ok(SelectOutcome::NotApplicable {
                video_id: id,
                reason: "not in library".into(),
            });
        }
        let step = Step {
            env,
            cmd,
            cfg,
            video: &video,
            work: &work,
            id: &id,
        };
        match cmd.action {
            EncodeSelectV1Action::Queue => self.select_queue(&step, &mut marker).await,
            EncodeSelectV1Action::Exclude => self.select_exclude(&step, &mut marker).await,
            EncodeSelectV1Action::Include => self.select_include(&step, &mut marker).await,
        }
    }

    async fn select_queue(
        &self,
        st: &Step<'_>,
        marker: &mut Option<IngestMarker>,
    ) -> Result<SelectOutcome, DecideError> {
        let Some(m) = marker.as_mut() else {
            tracing::warn!(video_id = %st.id, "encode.select(queue): no ingest marker under work/");
            let failed = self.select_failed(st, 1, "kein Arbeitsordner unter work/")?;
            self.emit.emit::<EncodeFailedV1>(&failed).await?;
            return Ok(SelectOutcome::Failed {
                video_id: st.id.to_owned(),
                detail: detail_of(&failed),
            });
        };
        let active = matches!(
            st.video.encode_status,
            Some(EncodeStatus::Queued | EncodeStatus::Encoding)
        );
        if active || !catalog_caught_up(st.video, m) {
            tracing::info!(video_id = %st.id, active, "encode.select(queue): job already active, ignored");
            return self.commit(st, m, recorded("already active")).await;
        }
        match self
            .plan_manual(st, m, EncodeScheduledV1Reason::Manual)
            .await
        {
            Ok(outcome) => {
                m.encode_excluded = None;
                self.commit(st, m, outcome).await
            }
            Err(DecideError::Permanent(detail)) => {
                tracing::warn!(video_id = %st.id, %detail, "encode.select(queue) refused");
                let failed = self.select_failed(st, m.retries.len() + 1, &detail)?;
                let outcome = SelectionOutcome::Failed {
                    failed: Box::new(failed),
                };
                self.commit(st, m, outcome).await
            }
            Err(e) => Err(e),
        }
    }

    async fn select_exclude(
        &self,
        st: &Step<'_>,
        marker: &mut Option<IngestMarker>,
    ) -> Result<SelectOutcome, DecideError> {
        let status = st.video.encode_status;
        let command_id = st.env.id.to_string();
        let mut cancel = matches!(status, Some(EncodeStatus::Queued | EncodeStatus::Encoding));
        // The catalog may have projected this very exclusion already; the state before is
        // unknown then, so cancel whenever the analyzer built a job for the video.
        let projected = status == Some(EncodeStatus::Excluded)
            && st
                .video
                .encode_status_event_id
                .as_ref()
                .is_some_and(|e| e.as_str() == command_id);
        if projected && marker.as_ref().is_some_and(has_built_job) {
            cancel = true;
        }
        let cancel = if cancel {
            Some(self.cancel_envelope(st)?)
        } else {
            None
        };
        let Some(m) = marker.as_mut() else {
            tracing::warn!(video_id = %st.id, "encode.select(exclude): no ingest marker under work/; only cancelling");
            if let Some(c) = &cancel {
                self.emit.emit::<JobCancelV1>(c).await?;
            }
            return Ok(SelectOutcome::Excluded {
                video_id: st.id.to_owned(),
                cancelled: cancel.is_some(),
            });
        };
        m.encode_excluded = Some(command_id.clone());
        // The command ID is newer than every job built before: a job still waiting in
        // `VP_ENCODE` is superseded and acknowledged by the encoder without events.
        m.last_event_id = Some(command_id);
        let outcome = match cancel {
            Some(c) => SelectionOutcome::Cancel {
                cancel: Box::new(c),
            },
            None => recorded("excluded"),
        };
        self.commit(st, m, outcome).await
    }

    async fn select_include(
        &self,
        st: &Step<'_>,
        marker: &mut Option<IngestMarker>,
    ) -> Result<SelectOutcome, DecideError> {
        let Some(m) = marker.as_mut() else {
            tracing::warn!(video_id = %st.id, "encode.select(include): no ingest marker under work/");
            return Ok(SelectOutcome::Included {
                video_id: st.id.to_owned(),
                scheduled: None,
            });
        };
        m.encode_excluded = None;
        let idle = matches!(
            st.video.encode_status,
            None | Some(EncodeStatus::None | EncodeStatus::Excluded)
        );
        if m.encode_decision.is_none() {
            // `on_sorted` has not decided yet and will no longer see an exclusion.
            return self.commit(st, m, recorded("sort decision pending")).await;
        }
        if st.video.encode_profile.is_some() || !idle || !catalog_caught_up(st.video, m) {
            return self.commit(st, m, recorded("rules not checked")).await;
        }
        match self.plan_rules(st, m).await {
            Ok(Some(outcome)) => self.commit(st, m, outcome).await,
            Ok(None) => self.commit(st, m, recorded("rules not met")).await,
            Err(DecideError::Permanent(detail)) => {
                tracing::warn!(video_id = %st.id, %detail, "encode.select(include): no encode scheduled");
                self.commit(st, m, recorded(&detail)).await
            }
            Err(e) => Err(e),
        }
    }

    /// `encode.scheduled` + `encode.requested` for the current library file with the command's
    /// profile or the profile rules.
    async fn plan_manual(
        &self,
        st: &Step<'_>,
        m: &mut IngestMarker,
        reason: EncodeScheduledV1Reason,
    ) -> Result<SelectionOutcome, DecideError> {
        let file = LibraryFile::of(st.video)?;
        let probe = self.library_probe(&file).await?;
        let profile = resolve_profile(st.cmd.profile.as_ref(), &probe, st.cfg)?;
        let requested_by =
            (reason == EncodeScheduledV1Reason::Manual).then(|| st.cmd.requested_by.as_str());
        let (scheduled, request) =
            self.library_plan(st.env, m, &file, &probe, &profile, reason, requested_by)?;
        m.last_event_id = Some(request.id.to_string());
        m.last_scheduled_event_id = Some(scheduled.id.to_string());
        Ok(SelectionOutcome::Scheduled {
            profile,
            scheduled,
            request,
        })
    }

    /// Like [`Self::plan_manual`] for `include`, but only if the encode rules are met.
    async fn plan_rules(
        &self,
        st: &Step<'_>,
        m: &mut IngestMarker,
    ) -> Result<Option<SelectionOutcome>, DecideError> {
        let file = LibraryFile::of(st.video)?;
        let probe = self.library_probe(&file).await?;
        if let PolicyVerdict::Skip(reason) = evaluate(&st.cfg.encode_policy, &probe) {
            tracing::info!(video_id = %st.id, %reason, "encode.select(include): rules not met");
            return Ok(None);
        }
        let profile = resolve_profile(None, &probe, st.cfg)?;
        let (scheduled, request) = self.library_plan(
            st.env,
            m,
            &file,
            &probe,
            &profile,
            EncodeScheduledV1Reason::Rule,
            None,
        )?;
        m.last_event_id = Some(request.id.to_string());
        m.last_scheduled_event_id = Some(scheduled.id.to_string());
        Ok(Some(SelectionOutcome::Scheduled {
            profile,
            scheduled,
            request,
        }))
    }

    /// Stores the command's result in the marker, then sends it.
    async fn commit(
        &self,
        st: &Step<'_>,
        m: &mut IngestMarker,
        outcome: SelectionOutcome,
    ) -> Result<SelectOutcome, DecideError> {
        let rec = SelectionRecord {
            command_id: st.env.id.to_string(),
            action: st.cmd.action.to_string(),
            outcome,
        };
        m.selections.push(rec.clone());
        m.save(st.work).map_err(io_err(st.work))?;
        self.resend_selection(st.id, &rec).await
    }

    /// Sends the stored envelopes of a handled command (again) and reports its outcome.
    async fn resend_selection(
        &self,
        id: &str,
        rec: &SelectionRecord,
    ) -> Result<SelectOutcome, DecideError> {
        let video_id = id.to_owned();
        match &rec.outcome {
            SelectionOutcome::Scheduled {
                profile,
                scheduled,
                request,
            } => {
                self.emit.emit::<EncodeScheduledV1>(scheduled).await?;
                self.emit
                    .emit_to::<EncodeRequestedV1>(profile, request)
                    .await?;
                Ok(if rec.action == "include" {
                    SelectOutcome::Included {
                        video_id,
                        scheduled: Some(profile.clone()),
                    }
                } else {
                    SelectOutcome::Scheduled {
                        video_id,
                        profile: profile.clone(),
                    }
                })
            }
            SelectionOutcome::Cancel { cancel } => {
                self.emit.emit::<JobCancelV1>(cancel).await?;
                Ok(SelectOutcome::Excluded {
                    video_id,
                    cancelled: true,
                })
            }
            SelectionOutcome::Failed { failed } => {
                self.emit.emit::<EncodeFailedV1>(failed).await?;
                Ok(SelectOutcome::Failed {
                    video_id,
                    detail: detail_of(failed),
                })
            }
            SelectionOutcome::Recorded { note } => Ok(match rec.action.as_str() {
                "exclude" => SelectOutcome::Excluded {
                    video_id,
                    cancelled: false,
                },
                "include" => SelectOutcome::Included {
                    video_id,
                    scheduled: None,
                },
                _ => SelectOutcome::NotApplicable {
                    video_id,
                    reason: note.clone(),
                },
            }),
        }
    }

    fn select_failed(
        &self,
        st: &Step<'_>,
        attempt: usize,
        detail: &str,
    ) -> Result<Envelope, DecideError> {
        let profile = failed_profile(st.cmd.profile.as_ref(), st.video, st.cfg);
        self.encode_failed(
            st.env,
            &st.cmd.video_id,
            &profile,
            attempt,
            "SELECT_REJECTED",
            detail,
        )
    }

    fn cancel_envelope(&self, st: &Step<'_>) -> Result<Envelope, DecideError> {
        let cancel: JobCancelV1 = payload(json!({
            "video_id": st.cmd.video_id,
            "stage": "encode",
            "requested_by": st.cmd.requested_by,
        }))?;
        Ok(build_envelope(
            &cancel,
            &self.source,
            &EventContext::caused_by(st.env),
        )?)
    }
}

/// What a handler step needs from the command and the catalog.
struct Step<'a> {
    env: &'a Envelope,
    cmd: &'a EncodeSelectV1,
    cfg: &'a DecideConfig,
    video: &'a CatalogVideoGetResponseV1,
    work: &'a Path,
    id: &'a str,
}

fn recorded(note: &str) -> SelectionOutcome {
    SelectionOutcome::Recorded {
        note: note.to_owned(),
    }
}

/// The analyzer built an encode job for the video (rule, manual or retry).
fn has_built_job(m: &IngestMarker) -> bool {
    m.last_scheduled_event_id.is_some()
        || !m.retries.is_empty()
        || matches!(
            m.encode_decision.as_ref().map(|d| &d.verdict),
            Some(EncodeVerdict::Scheduled { .. })
        )
}

fn detail_of(e: &Envelope) -> String {
    e.data
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}
