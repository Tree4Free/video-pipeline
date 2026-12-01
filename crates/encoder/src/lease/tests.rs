use std::sync::Mutex;

use serde_json::json;
use vp_common::probe::parse_probe_json;

use super::*;
use crate::job::{EmitError, JobEvent};

const VIDEO: &str = "01HZX3K4M5N6P7Q8R9S0T1V2W3";
const H264_JSON: &str = include_str!("../../../common/tests/fixtures/probe/h264_mp4.json");

#[derive(Default)]
struct Collect {
    events: Mutex<Vec<JobEvent>>,
    fail: bool,
}

impl JobEmitter for Collect {
    async fn emit(&self, ev: JobEvent) -> Result<(), EmitError> {
        if self.fail {
            return Err(EmitError("nats down".into()));
        }
        self.events.lock().unwrap().push(ev);
        Ok(())
    }
}

fn request() -> EncodeRequestedV1 {
    serde_json::from_value(json!({
        "video_id": VIDEO,
        "path": format!("work/{VIDEO}/original.mp4"),
        "original_name": "Sommerlied.mp4",
        "inbox_relpath": "Konzerte/2024/Sommerlied.mp4",
        "profile": "av1-balanced",
        "source_probe": parse_probe_json(H264_JSON.as_bytes()).unwrap(),
    }))
    .unwrap()
}

fn lease(instance: &str, attempt: u64, max_deliver: i64) -> JobLease {
    JobLease {
        request: request(),
        attempt,
        max_deliver,
        instance: instance.into(),
        started_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn workdir(root: &Path) -> PathBuf {
    let d = root.join(VIDEO);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("part.bin"), b"x").unwrap();
    d
}

async fn run(root: &Path, instance: &str, fail: bool) -> (ReconcileReport, Vec<JobEvent>) {
    let sink = std::sync::Arc::new(Collect {
        fail,
        ..Default::default()
    });
    struct Shared(std::sync::Arc<Collect>);
    impl JobEmitter for Shared {
        async fn emit(&self, ev: JobEvent) -> Result<(), EmitError> {
            self.0.emit(ev).await
        }
    }
    let s = sink.clone();
    let report = reconcile(root, instance, move |_| Shared(s.clone())).await;
    let events = std::mem::take(&mut *sink.events.lock().unwrap());
    (report, events)
}

#[test]
fn guard_writes_and_removes_lease() {
    let dir = tempfile::tempdir().unwrap();
    let path = lease_path(dir.path(), VIDEO);
    {
        let _g = LeaseGuard::write(dir.path(), &lease("encoder@a", 1, 3));
        let back: JobLease = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back.attempt, 1);
        assert_eq!(back.instance, "encoder@a");
    }
    assert!(!path.exists());
}

#[tokio::test]
async fn last_attempt_emits_terminal_events() {
    let dir = tempfile::tempdir().unwrap();
    let wd = workdir(dir.path());
    std::mem::forget(LeaseGuard::write(dir.path(), &lease("encoder@a", 3, 3)));
    let (report, events) = run(dir.path(), "encoder@a", false).await;
    assert_eq!(report.rejected, 1);
    assert_eq!(events.len(), 2);
    match (&events[0], &events[1]) {
        (JobEvent::EncodeFailed(f), JobEvent::Rejected(r)) => {
            assert!(!f.will_retry);
            assert_eq!(f.error.to_string(), "interrupted");
            assert_eq!(r.reason.to_string(), "ENCODE_FAILED");
            assert_eq!(r.original_name.to_string(), "Sommerlied.mp4");
        }
        _ => panic!("unexpected events"),
    }
    assert!(!wd.exists());
    assert!(!lease_path(dir.path(), VIDEO).exists());
}

#[tokio::test]
async fn remaining_deliveries_emit_nothing_and_second_run_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let wd = workdir(dir.path());
    std::mem::forget(LeaseGuard::write(dir.path(), &lease("encoder@a", 1, 3)));
    let (report, events) = run(dir.path(), "encoder@a", false).await;
    assert_eq!(report.redelivered, 1);
    assert!(events.is_empty());
    assert!(!wd.exists());
    assert!(!lease_path(dir.path(), VIDEO).exists());
    let (again, events) = run(dir.path(), "encoder@a", false).await;
    assert_eq!(again, ReconcileReport::default());
    assert!(events.is_empty());
}

#[tokio::test]
async fn foreign_lease_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let wd = workdir(dir.path());
    std::mem::forget(LeaseGuard::write(dir.path(), &lease("encoder@b", 3, 3)));
    let (report, events) = run(dir.path(), "encoder@a", false).await;
    assert_eq!(report.foreign, 1);
    assert!(events.is_empty());
    assert!(wd.exists());
    assert!(lease_path(dir.path(), VIDEO).exists());
}

#[tokio::test]
async fn corrupt_lease_is_skipped_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = lease_path(dir.path(), VIDEO);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{not json").unwrap();
    let (report, events) = run(dir.path(), "encoder@a", false).await;
    assert_eq!(report.kept, 1);
    assert!(events.is_empty());
    assert!(path.exists());
}

#[tokio::test]
async fn emit_failure_keeps_lease() {
    let dir = tempfile::tempdir().unwrap();
    std::mem::forget(LeaseGuard::write(dir.path(), &lease("encoder@a", 3, 3)));
    let (report, _) = run(dir.path(), "encoder@a", true).await;
    assert_eq!(report.kept, 1);
    assert!(lease_path(dir.path(), VIDEO).exists());
}
