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
    // v0.7: a unique video waits in HASHED until the analyzer queues the sort (`sort.requested`);
    // `video.unique` itself only checks the source state (see `transition`).
    (
        "sort.requested",
        &[
            S::Hashed,
            S::Duplicate,
            S::SortQueued,
            // Retry of a video rejected before the sort (#338): `job.retry` set ENCODE_QUEUED.
            S::EncodeQueued,
            S::Rejected,
        ],
        S::SortQueued,
    ),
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
    // `encode.started` and `verify.completed` of the flow up to v0.6; for stored videos (v0.7)
    // they only concern `encode_status` and are handled in `transition`.
    (
        "encode.started",
        &[S::Hashed, S::Duplicate, S::EncodeQueued, S::Encoding],
        S::Encoding,
    ),
    ("verify.completed", &[S::Encoding], S::Verified),
    (
        "sort.completed",
        &[S::Verified, S::SortQueued, S::Unorganized, S::Rejected],
        S::Stored,
    ),
    (
        "sort.unorganized",
        &[S::Verified, S::SortQueued, S::Rejected],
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

/// Events in `VP_EVENTS` that cause the analyzer to publish `encode.requested.<profile>` and
/// that put a video into `ENCODE_QUEUED`.
///
/// `encode.requested` lives in the work queue `VP_ENCODE`, which the catalog does not read
/// (a second consumer would steal jobs; Design-Doc 4.3). Since v0.7 only `job.retry` with stage
/// `encode` (from `REJECTED`, or `orphaned` from `ENCODING`/`ENCODE_QUEUED`) is left for
/// videos that were not yet stored; `video.unique` and `duplicate.resolve` no longer queue an
/// encode (new videos do not pass through `ENCODE_QUEUED`/`ENCODING`/`VERIFIED`, Design-Doc 10).
pub const ENCODE_QUEUE_TRIGGERS: &[&str] = &["job.retry"];

/// States of a stored video: `encode.*` and `verify.*` events then only touch `encode_status`.
pub const STORED_STATES: &[VideoStatus] = &[S::Stored, S::Unorganized];

fn is_stored(from: Option<VideoStatus>) -> bool {
    from.is_some_and(|f| STORED_STATES.contains(&f))
}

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
        // v0.7: the video stays DUPLICATE until `sort.requested` queues the sort.
        "video.unique" => match from {
            Some(S::Hashed) => Transition::Keep,
            _ => Transition::Invalid {
                from,
                to: S::SortQueued,
            },
        },
        "encode.started" | "verify.completed" if is_stored(from) => Transition::Keep,
        "duplicate.resolve" => match data.get("action").and_then(Value::as_str) {
            Some("discard") => check(from, RESOLVE_FROM, S::Discarded),
            Some("replace" | "not_duplicate") => match from {
                Some(f) if RESOLVE_FROM.contains(&f) => Transition::Keep,
                _ => Transition::Invalid {
                    from,
                    to: S::SortQueued,
                },
            },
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
        // A probe or hash retry of a rejected video (#427) goes back to the state before that
        // stage: the analyzer probes again (`video.probed` from INGESTED) or queues the hash job
        // again (`video.hashed` from PROBED); a repeated reject returns to REJECTED.
        "job.retry" => {
            let stage = data.get("stage").and_then(Value::as_str);
            let encode = stage == Some("encode");
            let orphaned = data.get("orphaned").and_then(Value::as_bool) == Some(true);
            match from {
                Some(S::Rejected) if encode => Transition::To(S::EncodeQueued),
                Some(S::Rejected) if matches!(stage, Some("ingest" | "probe")) => {
                    Transition::To(S::Ingested)
                }
                Some(S::Rejected) if stage == Some("hash") => Transition::To(S::Probed),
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
            ("encode.started", Some(S::EncodeQueued), S::Encoding),
            // Flow up to v0.6 on rebuild: `video.unique` no longer queues, so the encoder
            // starts straight from HASHED / DUPLICATE.
            ("encode.started", Some(S::Hashed), S::Encoding),
            ("encode.started", Some(S::Duplicate), S::Encoding),
            // v0.7: sort before encode.
            ("sort.requested", Some(S::Hashed), S::SortQueued),
            ("sort.requested", Some(S::Duplicate), S::SortQueued),
            ("sort.requested", Some(S::SortQueued), S::SortQueued),
            ("sort.requested", Some(S::EncodeQueued), S::SortQueued),
            ("sort.requested", Some(S::Rejected), S::SortQueued),
            ("sort.completed", Some(S::SortQueued), S::Stored),
            ("sort.unorganized", Some(S::SortQueued), S::Unorganized),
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
            assert_eq!(r, Transition::Keep, "{action}");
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
    fn job_retry_probe_and_hash_from_rejected() {
        for stage in ["ingest", "probe"] {
            assert_eq!(
                retry(stage, Some(S::Rejected)),
                Transition::To(S::Ingested),
                "{stage}"
            );
        }
        assert_eq!(retry("hash", Some(S::Rejected)), Transition::To(S::Probed));
        for from in [Some(S::Ingested), Some(S::Probed), Some(S::Stored), None] {
            for stage in ["probe", "hash"] {
                assert_eq!(
                    retry(stage, from),
                    Transition::Keep,
                    "{stage} from {from:?}"
                );
            }
        }
    }

    #[test]
    fn job_retry_other_cases_keep() {
        for stage in ["sort", "verify"] {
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
    fn sort_requested_only_from_allowed_sources() {
        for from in [
            S::Ingested,
            S::Probed,
            S::HashQueued,
            S::Encoding,
            S::Verified,
            S::Stored,
            S::Unorganized,
            S::Discarded,
            S::Replaced,
        ] {
            assert_eq!(
                t("sort.requested", Some(from)),
                Transition::Invalid {
                    from: Some(from),
                    to: S::SortQueued
                },
                "{from:?}"
            );
        }
        assert!(matches!(
            t("sort.requested", None),
            Transition::Invalid { .. }
        ));
    }

    #[test]
    fn unique_and_resolve_keep_state_since_v07() {
        assert_eq!(t("video.unique", Some(S::Hashed)), Transition::Keep);
        for action in ["replace", "not_duplicate"] {
            for from in [S::Hashed, S::Probed, S::SortQueued] {
                let r = transition(
                    "duplicate.resolve",
                    &json!({ "action": action }),
                    Some(from),
                );
                assert!(matches!(r, Transition::Invalid { .. }), "{action} {from:?}");
            }
        }
    }

    #[test]
    fn encode_events_on_stored_videos_keep_status() {
        for from in [S::Stored, S::Unorganized] {
            for ty in ["encode.started", "verify.completed"] {
                assert_eq!(t(ty, Some(from)), Transition::Keep, "{ty} {from:?}");
            }
        }
        // Not stored and not in the old flow: still invalid.
        for ty in ["encode.started", "verify.completed"] {
            assert!(matches!(
                t(ty, Some(S::SortQueued)),
                Transition::Invalid { .. }
            ));
        }
    }

    #[test]
    fn encode_started_only_from_queue() {
        for from in [S::Rejected, S::Probed, S::SortQueued, S::Discarded] {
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
            Some(S::SortQueued),
            None,
        ] {
            assert!(
                matches!(t("video.unique", from), Transition::Invalid { .. }),
                "{from:?}"
            );
        }
    }
}
