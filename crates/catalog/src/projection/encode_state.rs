//! Second state machine: `videos.encode_status` for the optional encoding (Design-Doc 6.8, 10).
//!
//! The machine only runs for stored videos (`STORED`/`UNORGANIZED`). Events of the flow up to
//! v0.6 (encode before sorting) never touch it while the video is still in `ENCODING`,
//! `VERIFIED`, …; on rebuild the encode is accounted for when the video is sorted
//! (`sort.completed`/`sort.unorganized` from `VERIFIED` → `DONE`). `encode.scheduled` is the one
//! event that is invalid for a video that is not stored.

use serde_json::Value;

use super::state::STORED_STATES;
use crate::db::videos::EncodeStatus as E;
use crate::db::videos::{EncodeStatus, VideoStatus};

/// Result of evaluating an event against the current `encode_status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeTransition {
    /// New status with the reason to store in `encode_detail`.
    To(EncodeStatus, Option<String>),
    /// The event does not change `encode_status`.
    Keep,
    /// Transition not allowed by the table.
    Invalid {
        from: EncodeStatus,
        to: EncodeStatus,
    },
}

fn str_of<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    data.get(key).and_then(Value::as_str)
}

fn join(head: String, detail: Option<&str>) -> Option<String> {
    Some(match detail.filter(|d| !d.is_empty()) {
        Some(d) => format!("{head}: {d}"),
        None => head,
    })
}

fn invalid(from: EncodeStatus, to: EncodeStatus) -> EncodeTransition {
    EncodeTransition::Invalid { from, to }
}

/// Evaluates `event_type` (payload `data`) for a video in `video_status` whose encode status is
/// `from`. `encoded`: the video already carries encode results (`encode_profile`).
pub fn encode_transition(
    event_type: &str,
    data: &Value,
    video_status: VideoStatus,
    from: EncodeStatus,
    encoded: bool,
) -> EncodeTransition {
    use EncodeTransition::{Keep, To};
    // Flow up to v0.6: the encode finished before the sort, so the sort completes it.
    // (A sort retry of a rejected video that was encoded before the sort counts the same.)
    if matches!(event_type, "sort.completed" | "sort.unorganized")
        && (video_status == VideoStatus::Verified
            || (video_status == VideoStatus::Rejected && encoded))
    {
        return if from == E::Done {
            Keep
        } else {
            To(E::Done, None)
        };
    }
    if !STORED_STATES.contains(&video_status) {
        return match event_type {
            "encode.scheduled" => invalid(from, E::Queued),
            _ => Keep,
        };
    }
    let active = matches!(from, E::Queued | E::Encoding);
    match event_type {
        "encode.scheduled" => To(E::Queued, None),
        "encode.started" => match from {
            E::Queued | E::Encoding => To(E::Encoding, None),
            // The cancel after `exclude` is still running.
            E::Excluded => Keep,
            _ => invalid(from, E::Encoding),
        },
        "encode.skipped" => match from {
            E::Queued | E::Encoding => {
                let size = |k: &str| data.get(k).and_then(Value::as_u64).unwrap_or(0);
                let head = format!(
                    "{}: source {} B, result {} B, min saving {}%",
                    str_of(data, "reason").unwrap_or("NOT_SMALLER"),
                    size("source_size_bytes"),
                    size("result_size_bytes"),
                    data.get("min_saving_percent")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                );
                To(E::Skipped, join(head, str_of(data, "detail")))
            }
            E::Excluded => Keep,
            _ => invalid(from, E::Skipped),
        },
        "library.reencoded" => match str_of(data, "outcome") {
            // The file was swapped: a fact, whatever the status was.
            Some("applied") => To(E::Done, None),
            Some("discarded") if active => To(
                E::Skipped,
                join(
                    str_of(data, "reason").unwrap_or("DISCARDED").to_owned(),
                    str_of(data, "detail"),
                ),
            ),
            _ => Keep,
        },
        "encode.failed" | "verify.failed" => {
            if data.get("will_retry").and_then(Value::as_bool) != Some(false)
                || matches!(from, E::Excluded | E::Done)
            {
                return Keep;
            }
            let head = if event_type == "encode.failed" {
                str_of(data, "error").unwrap_or("encode failed").to_owned()
            } else {
                let checks: Vec<&str> = data
                    .get("failed_checks")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                format!("verify failed: {}", checks.join(","))
            };
            To(E::Failed, join(head, str_of(data, "detail")))
        }
        "encode.select" => match str_of(data, "action") {
            Some("exclude") => To(E::Excluded, None),
            Some("include") if from == E::Excluded => {
                To(if encoded { E::Done } else { E::NotEncoded }, None)
            }
            _ => Keep,
        },
        "job.retry" if str_of(data, "stage") == Some("encode") => {
            let orphaned = data.get("orphaned").and_then(Value::as_bool) == Some(true);
            if from == E::Failed || (orphaned && active) {
                To(E::Queued, None)
            } else {
                Keep
            }
        }
        _ => Keep,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use VideoStatus as V;

    fn tr(ty: &str, data: Value, from: E) -> EncodeTransition {
        encode_transition(ty, &data, V::Stored, from, false)
    }

    fn to(s: E) -> EncodeTransition {
        EncodeTransition::To(s, None)
    }

    fn inv(from: E, to: E) -> EncodeTransition {
        EncodeTransition::Invalid { from, to }
    }

    #[test]
    fn scheduled_queues_from_every_status_of_a_stored_video() {
        for from in E::ALL {
            for v in [V::Stored, V::Unorganized] {
                let t = encode_transition("encode.scheduled", &json!({}), v, from, false);
                assert_eq!(t, to(E::Queued), "{from:?} {v:?}");
            }
        }
    }

    #[test]
    fn scheduled_is_invalid_for_videos_that_are_not_stored() {
        for v in [V::Hashed, V::SortQueued, V::Rejected, V::Replaced] {
            let t = encode_transition("encode.scheduled", &json!({}), v, E::NotEncoded, false);
            assert_eq!(t, inv(E::NotEncoded, E::Queued), "{v:?}");
        }
    }

    #[test]
    fn started_from_queued_and_encoding_only() {
        for from in [E::Queued, E::Encoding] {
            assert_eq!(tr("encode.started", json!({}), from), to(E::Encoding));
        }
        assert_eq!(
            tr("encode.started", json!({}), E::Excluded),
            EncodeTransition::Keep
        );
        for from in [E::NotEncoded, E::Done, E::Skipped, E::Failed] {
            assert_eq!(
                tr("encode.started", json!({}), from),
                inv(from, E::Encoding),
                "{from:?}"
            );
        }
    }

    #[test]
    fn skipped_carries_reason_and_sizes() {
        let data = json!({
            "reason": "NOT_SMALLER", "source_size_bytes": 1000, "result_size_bytes": 950,
            "min_saving_percent": 10.0, "detail": "tiny gain"
        });
        for from in [E::Queued, E::Encoding] {
            assert_eq!(
                tr("encode.skipped", data.clone(), from),
                EncodeTransition::To(
                    E::Skipped,
                    Some(
                        "NOT_SMALLER: source 1000 B, result 950 B, min saving 10%: tiny gain"
                            .into()
                    )
                )
            );
        }
        for from in [E::NotEncoded, E::Done, E::Failed, E::Skipped] {
            assert_eq!(
                tr("encode.skipped", data.clone(), from),
                inv(from, E::Skipped)
            );
        }
        assert_eq!(
            tr("encode.skipped", data, E::Excluded),
            EncodeTransition::Keep
        );
    }

    #[test]
    fn reencoded_applied_is_done_from_every_status() {
        for from in E::ALL {
            assert_eq!(
                tr("library.reencoded", json!({"outcome": "applied"}), from),
                to(E::Done),
                "{from:?}"
            );
        }
    }

    #[test]
    fn reencoded_discarded_skips_only_active_jobs() {
        let data =
            json!({"outcome": "discarded", "reason": "VIDEO_REPLACED", "detail": "new file"});
        for from in [E::Queued, E::Encoding] {
            assert_eq!(
                tr("library.reencoded", data.clone(), from),
                EncodeTransition::To(E::Skipped, Some("VIDEO_REPLACED: new file".into()))
            );
        }
        for from in [E::NotEncoded, E::Done, E::Skipped, E::Failed, E::Excluded] {
            assert_eq!(
                tr("library.reencoded", data.clone(), from),
                EncodeTransition::Keep,
                "{from:?}"
            );
        }
    }

    #[test]
    fn final_failures_set_failed() {
        let enc = json!({"will_retry": false, "error": "ffmpeg died", "detail": "exit 1"});
        let ver = json!({"will_retry": false, "failed_checks": ["decode", "duration"]});
        for from in [E::NotEncoded, E::Queued, E::Encoding, E::Skipped, E::Failed] {
            assert_eq!(
                tr("encode.failed", enc.clone(), from),
                EncodeTransition::To(E::Failed, Some("ffmpeg died: exit 1".into())),
                "{from:?}"
            );
            assert_eq!(
                tr("verify.failed", ver.clone(), from),
                EncodeTransition::To(E::Failed, Some("verify failed: decode,duration".into())),
                "{from:?}"
            );
        }
        // Cancel after `exclude` and late events after a successful swap change nothing.
        for from in [E::Excluded, E::Done] {
            assert_eq!(
                tr("encode.failed", enc.clone(), from),
                EncodeTransition::Keep
            );
            assert_eq!(
                tr("verify.failed", ver.clone(), from),
                EncodeTransition::Keep
            );
        }
    }

    #[test]
    fn retryable_failures_keep() {
        let enc = json!({"will_retry": true, "error": "x"});
        let ver = json!({"will_retry": true, "failed_checks": ["decode"]});
        for from in E::ALL {
            assert_eq!(
                tr("encode.failed", enc.clone(), from),
                EncodeTransition::Keep
            );
            assert_eq!(
                tr("verify.failed", ver.clone(), from),
                EncodeTransition::Keep
            );
        }
    }

    #[test]
    fn select_exclude_include_queue() {
        for from in E::ALL {
            assert_eq!(
                tr("encode.select", json!({"action": "exclude"}), from),
                to(E::Excluded),
                "{from:?}"
            );
            assert_eq!(
                tr("encode.select", json!({"action": "queue"}), from),
                EncodeTransition::Keep
            );
            if from != E::Excluded {
                assert_eq!(
                    tr("encode.select", json!({"action": "include"}), from),
                    EncodeTransition::Keep,
                    "{from:?}"
                );
            }
        }
        let include = json!({"action": "include"});
        assert_eq!(
            encode_transition("encode.select", &include, V::Stored, E::Excluded, false),
            to(E::NotEncoded)
        );
        assert_eq!(
            encode_transition("encode.select", &include, V::Stored, E::Excluded, true),
            to(E::Done)
        );
    }

    #[test]
    fn retry_requeues_failed_and_orphaned() {
        let plain = json!({"stage": "encode"});
        let orphaned = json!({"stage": "encode", "orphaned": true});
        assert_eq!(tr("job.retry", plain.clone(), E::Failed), to(E::Queued));
        assert_eq!(tr("job.retry", orphaned.clone(), E::Failed), to(E::Queued));
        for from in [E::Encoding, E::Queued] {
            assert_eq!(tr("job.retry", orphaned.clone(), from), to(E::Queued));
            assert_eq!(
                tr("job.retry", plain.clone(), from),
                EncodeTransition::Keep,
                "{from:?}"
            );
        }
        for from in [E::NotEncoded, E::Done, E::Skipped, E::Excluded] {
            assert_eq!(
                tr("job.retry", orphaned.clone(), from),
                EncodeTransition::Keep
            );
        }
        assert_eq!(
            tr("job.retry", json!({"stage": "sort"}), E::Failed),
            EncodeTransition::Keep
        );
    }

    #[test]
    fn old_flow_events_do_not_touch_the_machine() {
        let enc = json!({"will_retry": false, "error": "x"});
        for v in [
            V::Encoding,
            V::EncodeQueued,
            V::Verified,
            V::Hashed,
            V::Rejected,
        ] {
            for (ty, data) in [
                ("encode.started", json!({})),
                ("encode.failed", enc.clone()),
                ("encode.select", json!({"action": "exclude"})),
                ("job.retry", json!({"stage": "encode", "orphaned": true})),
                ("library.reencoded", json!({"outcome": "applied"})),
            ] {
                assert_eq!(
                    encode_transition(ty, &data, v, E::NotEncoded, false),
                    EncodeTransition::Keep,
                    "{ty} {v:?}"
                );
            }
        }
    }

    #[test]
    fn sort_after_old_flow_encode_is_done() {
        for ty in ["sort.completed", "sort.unorganized"] {
            assert_eq!(
                encode_transition(ty, &json!({}), V::Verified, E::NotEncoded, true),
                to(E::Done)
            );
            assert_eq!(
                encode_transition(ty, &json!({}), V::Rejected, E::NotEncoded, true),
                to(E::Done)
            );
            // Redelivery after the status already moved: nothing to do.
            assert_eq!(
                encode_transition(ty, &json!({}), V::Verified, E::Done, true),
                EncodeTransition::Keep
            );
            // v0.7 sort without encode.
            assert_eq!(
                encode_transition(ty, &json!({}), V::SortQueued, E::NotEncoded, false),
                EncodeTransition::Keep
            );
        }
    }
}
