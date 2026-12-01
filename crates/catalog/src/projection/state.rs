//! Zustandsmaschine für `videos.status` als Übergangstabelle (Design-Doc 10).

use serde_json::Value;

use crate::db::videos::VideoStatus as S;
use crate::db::videos::VideoStatus;

/// Ergebnis der Auswertung eines Events gegen den aktuellen Status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// Neuer Status.
    To(VideoStatus),
    /// Event verändert den Status nicht.
    Keep,
    /// Übergang laut Tabelle nicht erlaubt.
    Invalid {
        from: Option<VideoStatus>,
        to: VideoStatus,
    },
}

/// `(Event-Typ, erlaubte Quellen, Ziel)`. Eine leere Quellenliste bedeutet „neues Video“.
pub const TABLE: &[(&str, &[VideoStatus], VideoStatus)] = &[
    ("video.ingested", &[], S::Ingested),
    ("video.probed", &[S::Ingested], S::Probed),
    (
        "hash.requested",
        &[S::Probed, S::HashQueued, S::Hashed, S::Rejected],
        S::HashQueued,
    ),
    ("video.hashed", HASHED_FROM, S::Hashed),
    ("video.duplicate_detected", &[S::Hashed], S::Duplicate),
    ("video.unique", &[S::Hashed], S::EncodeQueued),
    (
        "encode.requested",
        &[
            S::Hashed,
            S::Duplicate,
            S::EncodeQueued,
            S::Encoding,
            S::Rejected,
        ],
        S::EncodeQueued,
    ),
    (
        "encode.started",
        &[S::EncodeQueued, S::Encoding],
        S::Encoding,
    ),
    ("verify.completed", &[S::Encoding], S::Verified),
    (
        "sort.completed",
        &[S::Verified, S::Unorganized, S::Rejected],
        S::Stored,
    ),
    (
        "sort.unorganized",
        &[S::Verified, S::Rejected],
        S::Unorganized,
    ),
];

/// Sources of `video.hashed`.
///
/// The catalog never sees `hash.requested`: it is a work-queue message in `VP_HASH`, which
/// the catalog does not read (a second consumer would steal jobs; Design-Doc 4.3). The
/// analyzer queues the hash job right after `video.probed`, so in operation `PROBED`
/// means "waiting in the hash queue" and `video.hashed` follows from there.
pub const HASHED_FROM: &[VideoStatus] = &[S::Probed, S::HashQueued];

/// Events in `VP_EVENTS` that cause the analyzer to publish `encode.requested.<profile>`.
///
/// `encode.requested` lives in the work queue `VP_ENCODE`, which the catalog does not read
/// (a second consumer would steal jobs; Design-Doc 4.3). The catalog derives `ENCODE_QUEUED`
/// from these triggers instead: `video.unique`, `duplicate.resolve` (replace / not_duplicate)
/// and `job.retry` with stage `encode` (from `REJECTED`, or `orphaned` from `ENCODING`).
pub const ENCODE_QUEUE_TRIGGERS: &[&str] = &["video.unique", "duplicate.resolve", "job.retry"];

/// Quellen von `video.rejected`: alles außer Endzuständen.
const NOT_REJECTABLE: &[VideoStatus] = &[S::Stored, S::Replaced, S::Discarded];

/// Quellen von `duplicate.resolve`.
const RESOLVE_FROM: &[VideoStatus] = &[S::Duplicate];

fn check(from: Option<VideoStatus>, allowed: &[VideoStatus], to: VideoStatus) -> Transition {
    match from {
        Some(f) if allowed.contains(&f) => Transition::To(to),
        _ => Transition::Invalid { from, to },
    }
}

/// Wertet `event_type` (mit Payload `data`) gegen `from` aus. `from = None`: Video existiert nicht.
pub fn transition(event_type: &str, data: &Value, from: Option<VideoStatus>) -> Transition {
    match event_type {
        "video.ingested" => match from {
            None => Transition::To(S::Ingested),
            Some(_) => Transition::Keep, // erneute Zustellung / Neuaufbau
        },
        "video.hashed" => {
            // Nur der letzte Chunk setzt HASHED.
            let last = match data.get("chunk") {
                Some(c) if c.is_object() => {
                    let index = c.get("index").and_then(Value::as_u64);
                    let count = c.get("count").and_then(Value::as_u64);
                    matches!((index, count), (Some(i), Some(n)) if i + 1 >= n)
                }
                _ => true,
            };
            if last {
                check(from, HASHED_FROM, S::Hashed)
            } else {
                Transition::Keep
            }
        }
        "duplicate.resolve" => match data.get("action").and_then(Value::as_str) {
            Some("discard") => check(from, RESOLVE_FROM, S::Discarded),
            Some("replace" | "not_duplicate") => check(from, RESOLVE_FROM, S::EncodeQueued),
            _ => match from {
                Some(f) if RESOLVE_FROM.contains(&f) => Transition::Keep,
                _ => Transition::Invalid {
                    from,
                    to: S::Duplicate,
                },
            },
        },
        // An encode retry of a rejected video queues a job, and so does an `orphaned` encode retry
        // of an `ENCODING`/`ENCODE_QUEUED` video (analyzer checks REJECTED, or
        // ENCODE_QUEUED with `status_event_id` == this command's id, since the catalog may project
        // the retry before the analyzer queries the status; #249).
        // Any other retry is not an invalid transition and must not warn.
        "job.retry" => {
            let encode = data.get("stage").and_then(Value::as_str) == Some("encode");
            let orphaned = data.get("orphaned").and_then(Value::as_bool) == Some(true);
            match from {
                Some(S::Rejected) if encode => Transition::To(S::EncodeQueued),
                // Watchdog / orphan-aware manual retry: the analyzer re-queues the encode.
                Some(S::Encoding | S::EncodeQueued) if encode && orphaned => {
                    Transition::To(S::EncodeQueued)
                }
                _ => Transition::Keep,
            }
        }
        "video.rejected" => match from {
            Some(f) if NOT_REJECTABLE.contains(&f) => Transition::Invalid {
                from,
                to: S::Rejected,
            },
            Some(_) => Transition::To(S::Rejected),
            // Reject ohne Videozeile: nichts zu ändern.
            None => Transition::Keep,
        },
        t => match TABLE.iter().find(|(name, ..)| *name == t) {
            Some((_, allowed, to)) => check(from, allowed, *to),
            None => Transition::Keep,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(ty: &str, from: Option<VideoStatus>) -> Transition {
        transition(ty, &json!({}), from)
    }

    #[test]
    fn table_covers_design_doc_paths() {
        let path = [
            ("video.ingested", None, S::Ingested),
            ("video.probed", Some(S::Ingested), S::Probed),
            ("hash.requested", Some(S::Probed), S::HashQueued),
            ("video.hashed", Some(S::Probed), S::Hashed),
            ("video.hashed", Some(S::HashQueued), S::Hashed),
            ("video.duplicate_detected", Some(S::Hashed), S::Duplicate),
            ("encode.requested", Some(S::Duplicate), S::EncodeQueued),
            ("video.unique", Some(S::Hashed), S::EncodeQueued),
            ("encode.started", Some(S::EncodeQueued), S::Encoding),
            ("verify.completed", Some(S::Encoding), S::Verified),
            ("sort.completed", Some(S::Verified), S::Stored),
            ("sort.unorganized", Some(S::Verified), S::Unorganized),
            ("sort.completed", Some(S::Unorganized), S::Stored),
            // Retry of a sort reject (#212).
            ("sort.completed", Some(S::Rejected), S::Stored),
            ("sort.unorganized", Some(S::Rejected), S::Unorganized),
            ("encode.requested", Some(S::Hashed), S::EncodeQueued),
        ];
        for (ty, from, to) in path {
            assert_eq!(t(ty, from), Transition::To(to), "{ty} from {from:?}");
        }
        let discard = transition(
            "duplicate.resolve",
            &json!({"action": "discard"}),
            Some(S::Duplicate),
        );
        assert_eq!(discard, Transition::To(S::Discarded));
        for action in ["replace", "not_duplicate"] {
            let r = transition(
                "duplicate.resolve",
                &json!({ "action": action }),
                Some(S::Duplicate),
            );
            assert_eq!(r, Transition::To(S::EncodeQueued), "{action}");
        }
        let defer = transition(
            "duplicate.resolve",
            &json!({"action": "defer"}),
            Some(S::Duplicate),
        );
        assert_eq!(defer, Transition::Keep);
        let replace_from_hashed = transition(
            "duplicate.resolve",
            &json!({"action": "replace"}),
            Some(S::Hashed),
        );
        assert!(matches!(replace_from_hashed, Transition::Invalid { .. }));
        assert_eq!(t("encode.failed", Some(S::Encoding)), Transition::Keep);
    }

    #[test]
    fn invalid_transition_detected() {
        assert_eq!(
            t("verify.completed", Some(S::Probed)),
            Transition::Invalid {
                from: Some(S::Probed),
                to: S::Verified
            }
        );
        assert!(matches!(
            t("video.probed", None),
            Transition::Invalid { .. }
        ));
    }

    #[test]
    fn rejected_not_from_terminal_states() {
        for s in [S::Stored, S::Replaced, S::Discarded] {
            assert!(matches!(
                t("video.rejected", Some(s)),
                Transition::Invalid { .. }
            ));
        }
        assert_eq!(
            t("video.rejected", Some(S::Probed)),
            Transition::To(S::Rejected)
        );
        assert_eq!(t("video.rejected", None), Transition::Keep);
    }

    #[test]
    fn hash_requested_allows_retry_from_rejected() {
        assert_eq!(
            t("hash.requested", Some(S::Rejected)),
            Transition::To(S::HashQueued)
        );
    }

    #[test]
    fn chunked_hash_only_last_chunk_transitions() {
        let first = json!({"chunk": {"index": 0, "count": 2}});
        let last = json!({"chunk": {"index": 1, "count": 2}});
        assert_eq!(
            transition("video.hashed", &first, Some(S::HashQueued)),
            Transition::Keep
        );
        assert_eq!(
            transition("video.hashed", &last, Some(S::HashQueued)),
            Transition::To(S::Hashed)
        );
    }

    #[test]
    fn hashed_from_probed() {
        assert_eq!(
            transition("video.hashed", &json!({}), Some(S::Probed)),
            Transition::To(S::Hashed)
        );
        let first = json!({"chunk": {"index": 0, "count": 2}});
        let last = json!({"chunk": {"index": 1, "count": 2}});
        assert_eq!(
            transition("video.hashed", &first, Some(S::Probed)),
            Transition::Keep
        );
        assert_eq!(
            transition("video.hashed", &last, Some(S::Probed)),
            Transition::To(S::Hashed)
        );
    }

    #[test]
    fn hashed_from_other_states_invalid() {
        for from in [
            Some(S::Ingested),
            Some(S::Hashed),
            Some(S::Encoding),
            Some(S::Stored),
            None,
        ] {
            assert_eq!(
                t("video.hashed", from),
                Transition::Invalid {
                    from,
                    to: S::Hashed
                },
                "{from:?}"
            );
        }
    }

    fn retry(stage: &str, from: Option<VideoStatus>) -> Transition {
        transition("job.retry", &json!({ "stage": stage }), from)
    }

    fn retry_orphaned(stage: &str, from: Option<VideoStatus>) -> Transition {
        transition(
            "job.retry",
            &json!({ "stage": stage, "orphaned": true }),
            from,
        )
    }

    #[test]
    fn orphaned_encode_retry_requeues_encoding_and_queued() {
        for from in [S::Encoding, S::EncodeQueued] {
            assert_eq!(
                retry_orphaned("encode", Some(from)),
                Transition::To(S::EncodeQueued),
                "{from:?}"
            );
        }
        assert_eq!(
            retry_orphaned("encode", Some(S::Rejected)),
            Transition::To(S::EncodeQueued)
        );
        for from in [Some(S::Hashed), Some(S::Probed), Some(S::Stored), None] {
            assert_eq!(retry_orphaned("encode", from), Transition::Keep, "{from:?}");
        }
        assert_eq!(retry_orphaned("hash", Some(S::Encoding)), Transition::Keep);
        let explicit_false = transition(
            "job.retry",
            &json!({ "stage": "encode", "orphaned": false }),
            Some(S::Encoding),
        );
        assert_eq!(explicit_false, Transition::Keep);
    }

    #[test]
    fn job_retry_encode_from_rejected() {
        assert_eq!(
            retry("encode", Some(S::Rejected)),
            Transition::To(S::EncodeQueued)
        );
    }

    #[test]
    fn job_retry_other_cases_keep() {
        for stage in ["hash", "sort", "verify"] {
            assert_eq!(retry(stage, Some(S::Rejected)), Transition::Keep, "{stage}");
        }
        for from in [
            Some(S::Encoding),
            Some(S::EncodeQueued),
            Some(S::Hashed),
            Some(S::Probed),
            None,
        ] {
            assert_eq!(retry("encode", from), Transition::Keep, "{from:?}");
        }
    }

    #[test]
    fn encode_started_only_from_queue() {
        for from in [S::Hashed, S::Duplicate, S::Rejected, S::Probed] {
            assert_eq!(
                t("encode.started", Some(from)),
                Transition::Invalid {
                    from: Some(from),
                    to: S::Encoding
                },
                "{from:?}"
            );
        }
    }

    #[test]
    fn unique_from_other_states_invalid() {
        for from in [
            Some(S::Probed),
            Some(S::Duplicate),
            Some(S::EncodeQueued),
            None,
        ] {
            assert!(
                matches!(t("video.unique", from), Transition::Invalid { .. }),
                "{from:?}"
            );
        }
    }
}
