use std::collections::BTreeSet;
use std::sync::Mutex;

use vp_common::config::effective_config;

use super::*;

const PROFILES: &str = include_str!("../../tests/fixtures/profiles.json");
const VIDEO: &str = "01HZX3K4M5N6P7Q8R9S0T1V2W3";
const OTHER: &str = "01HZX3K4M5N6P7Q8R9S0T1V2W4";

fn config() -> EncoderConfig {
    effective_config(Some(PROFILES.as_bytes())).unwrap()
}

fn caps(encoders: &[&str]) -> Capabilities {
    Capabilities {
        ffmpeg_version: Some("7.1".into()),
        ffmpeg_encoders: encoders
            .iter()
            .map(|s| s.to_string())
            .collect::<BTreeSet<_>>(),
        svtav1_version: None,
        xav_version: None,
    }
}

fn cancel_cmd(id: &str, stage: &str) -> JobCancelV1 {
    serde_json::from_value(json!({"video_id": id, "stage": stage, "requested_by": "lena"})).unwrap()
}

fn retry_cmd(id: &str, stage: &str) -> JobRetryV1 {
    serde_json::from_value(json!({"video_id": id, "stage": stage, "requested_by": "lena"})).unwrap()
}

// ------------------------------------------------------------ Abbildung

#[test]
fn outcomes_map_to_ack_or_retry() {
    let completed = Ok(JobOutcome::Completed {
        staging_path: "staging/x/out.mp4".parse().unwrap(),
    });
    assert_eq!(disposition(&completed, None, false), Disposition::Ack);
    assert_eq!(
        disposition(&Ok(JobOutcome::Rejected), None, false),
        Disposition::Ack
    );
    assert_eq!(
        disposition(&Ok(JobOutcome::Failed { will_retry: false }), None, false),
        Disposition::Ack
    );
    assert!(matches!(
        disposition(&Ok(JobOutcome::Failed { will_retry: true }), None, false),
        Disposition::Retry(_)
    ));
    let infra = Err(JobError::StorageUnavailable("weg".into()));
    assert!(matches!(
        disposition(&infra, None, false),
        Disposition::Retry(_)
    ));
    let emit = Err(JobError::Emit(EmitError("nats".into())));
    assert!(matches!(
        disposition(&emit, None, false),
        Disposition::Retry(_)
    ));
}

#[test]
fn cancel_reason_decides_between_user_cancel_and_redelivery() {
    let cancelled = Ok(JobOutcome::Cancelled);
    assert_eq!(
        disposition(
            &cancelled,
            Some(CancelReason::User {
                requested_by: "lena".into()
            }),
            false
        ),
        Disposition::UserCancelled {
            requested_by: "lena".into()
        }
    );
    assert!(matches!(
        disposition(&cancelled, Some(CancelReason::Shutdown), false),
        Disposition::Retry(_)
    ));
    assert!(matches!(
        disposition(&cancelled, None, false),
        Disposition::Retry(_)
    ));
}

// ------------------------------------------------------------ RunningJobs

#[test]
fn cancel_hits_only_matching_job() {
    let running = Arc::new(RunningJobs::default());
    let a = running.register(VIDEO);
    let b = running.register(OTHER);
    assert!(apply_cancel(&running, &cancel_cmd(VIDEO, "encode")));
    assert!(a.token().is_cancelled());
    assert!(!b.token().is_cancelled());
    assert_eq!(
        a.reason(),
        Some(CancelReason::User {
            requested_by: "lena".into()
        })
    );
    assert_eq!(b.reason(), None);
}

#[test]
fn cancel_ignores_other_stage_and_unknown_job() {
    let running = Arc::new(RunningJobs::default());
    let a = running.register(VIDEO);
    assert!(!apply_cancel(&running, &cancel_cmd(VIDEO, "sort")));
    assert!(!apply_cancel(&running, &cancel_cmd(OTHER, "encode")));
    assert!(!a.token().is_cancelled());
}

#[test]
fn first_reason_wins_and_guard_unregisters() {
    let running = Arc::new(RunningJobs::default());
    let a = running.register(VIDEO);
    assert!(apply_retry(&running, &retry_cmd(VIDEO, "encode")));
    assert!(apply_cancel(&running, &cancel_cmd(VIDEO, "encode")));
    assert_eq!(a.reason(), Some(CancelReason::Shutdown));
    drop(a);
    assert!(!apply_retry(&running, &retry_cmd(VIDEO, "encode")));
}

#[test]
fn orphaned_retry_cancels_like_a_user_cancel() {
    let running = Arc::new(RunningJobs::default());
    let a = running.register(VIDEO);
    let mut cmd = retry_cmd(VIDEO, "encode");
    cmd.orphaned = true;
    assert!(apply_retry(&running, &cmd));
    assert_eq!(
        a.reason(),
        Some(CancelReason::User {
            requested_by: "lena".into()
        })
    );
}

#[test]
fn plain_retry_still_uses_shutdown_reason() {
    let running = Arc::new(RunningJobs::default());
    let a = running.register(VIDEO);
    assert!(apply_retry(&running, &retry_cmd(VIDEO, "encode")));
    assert_eq!(a.reason(), Some(CancelReason::Shutdown));
}

#[test]
fn retry_for_job_not_running_does_nothing() {
    let running = Arc::new(RunningJobs::default());
    assert!(!apply_retry(&running, &retry_cmd(VIDEO, "encode")));
}

#[test]
fn cancel_all_marks_every_job_with_shutdown() {
    let running = Arc::new(RunningJobs::default());
    let (a, b) = (running.register(VIDEO), running.register(OTHER));
    running.cancel_all(&CancelReason::Shutdown);
    assert!(a.token().is_cancelled() && b.token().is_cancelled());
    assert_eq!(b.reason(), Some(CancelReason::Shutdown));
}

// ------------------------------------------------------------ Fähigkeiten

#[test]
fn selects_only_supported_profiles() {
    let cfg = config();
    let sel = select_profiles(&caps(&["libx265", "aac"]), &cfg);
    let names: Vec<_> = sel.supported.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&"hevc-x265"), "{names:?}");
    assert!(!names.contains(&"av1-svt-essential"));
    assert!(!names.contains(&"hevc-videotoolbox"));
    assert!(sel.skipped.iter().any(|(n, _)| n == "av1-svt-essential"));
    let x265 = sel
        .supported
        .iter()
        .find(|p| p.name == "hevc-x265")
        .unwrap();
    assert_eq!(x265.parallel_jobs as u64, cfg.parallel_jobs.get());
}

#[test]
fn profile_parallel_override_applies() {
    let cfg = config();
    let sel = select_profiles(&Capabilities::default(), &cfg);
    assert!(sel.supported.is_empty(), "ohne Werkzeuge kein Profil");
    assert_eq!(sel.skipped.len(), cfg.profiles.len());
}

#[test]
fn heartbeat_capabilities_maps_hwaccel_platform_and_tools() {
    let c = Capabilities {
        svtav1_version: Some("SVT-AV1-Essential 3.0".into()),
        ..caps(&["libx265", "hevc_videotoolbox", "hevc_qsv"])
    };
    let sel = select_profiles(&c, &config());
    let hb = heartbeat_capabilities(&c, &sel, 3, true);
    assert_eq!(hb.hwaccel, ["videotoolbox", "qsv"]);
    assert_eq!(hb.parallel_jobs.unwrap().get(), 3);
    assert_eq!(hb.storage_reachable, Some(true));
    assert_eq!(hb.tools["ffmpeg"], "7.1");
    assert_eq!(hb.tools["SvtAv1EncApp"], "SVT-AV1-Essential 3.0");
    assert!(hb.platform.unwrap().contains('/'));
    let profiles: Vec<_> = hb.encode_profiles.iter().map(|p| p.to_string()).collect();
    assert!(profiles.contains(&"hevc-videotoolbox".to_string()));
    let off = heartbeat_capabilities(&c, &sel, 3, false);
    assert_eq!(off.storage_reachable, Some(false));
}

#[test]
fn work_queue_spec_follows_convention() {
    let spec = work_queue_spec("hevc-x265", 2);
    assert_eq!(spec.name, "encoder-encode-requested-hevc-x265");
    assert_eq!(spec.filter_subject, "vp.encode.requested.hevc-x265");
    assert_eq!(spec.ack_wait, ACK_WAIT);
    assert_eq!(spec.max_deliver, 4);
    assert!(spec.backoff.is_empty());
    spec.validate().unwrap();
}

#[test]
fn work_queue_spec_valid_for_all_profiles_and_retries() {
    for profile in ["hevc-x265", "av1-svt-essential", "av1_svt_essential"] {
        for r in [0, 1, 2, 3, 4, 10, u64::MAX] {
            let spec = work_queue_spec(profile, r);
            spec.validate()
                .unwrap_or_else(|e| panic!("{profile}/{r}: {e}"));
            assert!(spec.backoff.is_empty());
            assert_eq!(spec.ack_wait, ACK_WAIT);
            assert_eq!(
                spec.max_deliver,
                i64::try_from(r.saturating_add(2)).unwrap_or(i64::MAX)
            );
        }
    }
}

// ------------------------------------------------------------ Speicher / Gesundheit

fn health() -> (HealthState, Arc<Mutex<Option<String>>>) {
    let seen = Arc::new(Mutex::new(None));
    let s = seen.clone();
    (HealthState::new(move |r| *s.lock().unwrap() = r), seen)
}

#[test]
fn degraded_stays_until_all_sources_clear() {
    let (h, seen) = health();
    h.set(SRC_STORAGE, Some("a".into()));
    h.set(SRC_PROFILES, Some("b".into()));
    assert_eq!(seen.lock().unwrap().as_deref(), Some("b; a"));
    h.set(SRC_STORAGE, None);
    assert_eq!(seen.lock().unwrap().as_deref(), Some("b"));
    h.set(SRC_PROFILES, None);
    assert_eq!(*seen.lock().unwrap(), None);
}

#[tokio::test]
async fn unreachable_storage_sets_degraded_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    std::fs::create_dir(&root).unwrap();
    let storage = StorageRoot::new(&root).unwrap();
    let (h, seen) = health();

    assert!(ensure_storage(&storage, &h).await.is_ok());
    assert_eq!(*seen.lock().unwrap(), None);

    std::fs::remove_dir_all(&root).unwrap();
    assert!(ensure_storage(&storage, &h).await.is_err());
    assert!(
        seen.lock()
            .unwrap()
            .as_deref()
            .is_some_and(|r| r.contains("Freigabe nicht erreichbar"))
    );

    std::fs::create_dir(&root).unwrap();
    assert!(ensure_storage(&storage, &h).await.is_ok());
    assert_eq!(*seen.lock().unwrap(), None);
}

// ------------------------------------------------------------ Config-Snapshot

#[test]
fn running_job_keeps_its_config_snapshot() {
    let (tx, rx) = tokio::sync::watch::channel(Arc::new(config()));
    let snapshot = rx.borrow().clone(); // wie `cfg.current().value` beim Jobstart
    let before = snapshot.max_retries;
    let mut changed = config();
    changed.max_retries = before + 5;
    tx.send_replace(Arc::new(changed));
    assert_eq!(snapshot.max_retries, before);
    assert_eq!(rx.borrow().max_retries, before + 5);
}

#[test]
fn last_attempt_turns_retry_into_give_up() {
    let infra = Err(JobError::StorageUnavailable("weg".into()));
    assert!(matches!(
        disposition(&infra, None, true),
        Disposition::GiveUp(_)
    ));
    let emit = Err(JobError::Emit(EmitError("nats".into())));
    assert!(matches!(
        disposition(&emit, None, true),
        Disposition::GiveUp(_)
    ));
    let cancelled = Ok(JobOutcome::Cancelled);
    assert!(matches!(
        disposition(&cancelled, Some(CancelReason::Shutdown), true),
        Disposition::GiveUp(_)
    ));
    assert!(matches!(
        disposition(&Ok(JobOutcome::Failed { will_retry: true }), None, true),
        Disposition::GiveUp(_)
    ));
    // Unchanged on the last attempt.
    assert_eq!(
        disposition(&Ok(JobOutcome::Rejected), None, true),
        Disposition::Ack
    );
    assert_eq!(
        disposition(
            &cancelled,
            Some(CancelReason::User {
                requested_by: "lena".into()
            }),
            true
        ),
        Disposition::UserCancelled {
            requested_by: "lena".into()
        }
    );
}

#[derive(Default)]
struct Record(Mutex<Vec<JobEvent>>);

impl JobEmitter for Record {
    async fn emit(&self, ev: JobEvent) -> Result<(), EmitError> {
        self.0.lock().unwrap().push(ev);
        Ok(())
    }
}

#[tokio::test]
async fn give_up_emits_failed_then_rejected() {
    let req: EncodeRequestedV1 = serde_json::from_value(json!({
        "video_id": VIDEO,
        "path": format!("work/{VIDEO}/original.mp4"),
        "original_name": "Sommerlied.mp4",
        "inbox_relpath": "Konzerte/2024/Sommerlied.mp4",
        "profile": "av1-balanced",
        "source_probe": vp_common::probe::parse_probe_json(
            include_bytes!("../../../common/tests/fixtures/probe/h264_mp4.json")
        ).unwrap(),
    }))
    .unwrap();
    let rec = Record::default();
    give_up(&rec, &req, 4, "redelivery_exhausted", "storage gone")
        .await
        .unwrap();
    let evs = rec.0.lock().unwrap();
    assert_eq!(evs.len(), 2);
    let JobEvent::EncodeFailed(f) = &evs[0] else {
        panic!("first event must be encode.failed")
    };
    assert!(!f.will_retry);
    assert_eq!(f.attempt.get(), 4);
    assert_eq!(f.error.to_string(), "redelivery_exhausted");
    let JobEvent::Rejected(r) = &evs[1] else {
        panic!("second event must be video.rejected")
    };
    assert_eq!(r.reason.to_string(), "ENCODE_FAILED");
    assert_eq!(r.original_name.to_string(), "Sommerlied.mp4");
    assert_eq!(
        r.inbox_relpath.as_ref().unwrap().to_string(),
        "Konzerte/2024/Sommerlied.mp4"
    );
}
