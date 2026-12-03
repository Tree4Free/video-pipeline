//! Orphaned-encode watchdog (#269): which videos with `encode_status` `ENCODING` get a
//! `job.retry`, and when.

mod support;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use support::*;
use vp_catalog::db::videos::{self, EncodeStatus, NewVideo, VideoStatus};
use vp_catalog::live::Clock;
use vp_catalog::watchdog::{TickReport, Watchdog};
use vp_common::generated::{CatalogConfig, EncodeProgressV1, Envelope};

const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
const LIVENESS: Duration = Duration::from_secs(900);

struct Fx {
    app: TestApp,
    now: Arc<Mutex<SystemTime>>,
    dog: Watchdog,
}

fn iso(t: SystemTime) -> String {
    DateTime::<Utc>::from(t).to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// `uptime`: how long the catalog "has been running" at the start of the test.
fn fx(uptime: Duration) -> Fx {
    let app = test_app();
    let now = Arc::new(Mutex::new(SystemTime::now()));
    let clock: Clock = {
        let now = now.clone();
        Arc::new(move || *now.lock().unwrap())
    };
    let started = *now.lock().unwrap() - uptime;
    let dog = Watchdog::new(app.state.clone(), clock, started);
    Fx { app, now, dog }
}

impl Fx {
    fn advance(&self, d: Duration) {
        *self.now.lock().unwrap() += d;
    }

    /// Inserts the video with `created_at == updated_at == at` (its last "event").
    async fn video(&self, corr: &str, status: VideoStatus, at: SystemTime) {
        let (corr, at) = (corr.to_owned(), iso(at));
        self.app
            .writer
            .call(move |conn| {
                videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr,
                        original_name: "x.mkv".into(),
                        origin: "manual".into(),
                        origin_ref: None,
                        status,
                        sha256_original: "s".into(),
                        created_at: at,
                    },
                )
            })
            .await
            .unwrap();
    }

    async fn old_video(&self, corr: &str, status: VideoStatus) {
        let at = *self.now.lock().unwrap() - Duration::from_secs(5_000);
        self.video(corr, status, at).await;
    }

    /// A stored video (v0.7) with the given `encode_status`, last event at `at`.
    async fn encode_video(&self, corr: &str, encode_status: EncodeStatus, at: SystemTime) {
        self.video(corr, VideoStatus::Stored, at).await;
        let (corr, at) = (corr.to_owned(), iso(at));
        self.app
            .writer
            .call(move |conn| {
                let id = videos::get_by_correlation(conn, &corr)?.unwrap().id;
                videos::set_encode_status(conn, id, encode_status, None, &at, None)
            })
            .await
            .unwrap();
    }

    async fn old_encoding(&self, corr: &str) {
        let at = *self.now.lock().unwrap() - Duration::from_secs(5_000);
        self.encode_video(corr, EncodeStatus::Encoding, at).await;
    }

    fn retries(&self) -> Vec<Envelope> {
        self.app
            .publisher
            .commands()
            .into_iter()
            .filter(|(s, _, _)| s == "vp.job.retry")
            .map(|(_, _, e)| e)
            .collect()
    }

    async fn record_progress(&self) {
        let p = format!(
            "{}/../../schemas/examples/encode.progress.v1.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let env: Envelope = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let msg: EncodeProgressV1 = serde_json::from_value(env.data.into()).unwrap();
        let at = *self.now.lock().unwrap();
        self.app.progress.record(&msg, "encoder@nas", at).await;
    }
}

#[tokio::test]
async fn orphaned_video_is_retried_once_per_window() {
    let f = fx(LIVENESS * 3);
    f.old_encoding(VID).await;

    let r = f.dog.tick().await;
    assert_eq!(
        r,
        TickReport {
            checked: 1,
            retried: 1,
            ..Default::default()
        }
    );
    let sent = f.retries();
    assert_eq!(sent.len(), 1);
    assert_retry_valid(&sent[0]);
    let d = &sent[0].data;
    assert_eq!(d["stage"], "encode");
    assert_eq!(d["orphaned"], true);
    assert_eq!(d["requested_by"], "watchdog");
    assert_eq!(d["video_id"], VID);
    assert_eq!(sent[0].correlation_id.as_ref().unwrap().to_string(), VID);

    // The projection has not landed yet: no second command within the window.
    f.advance(Duration::from_secs(60));
    let r = f.dog.tick().await;
    assert_eq!((r.retried, r.skipped_recent), (0, 1));
    assert_eq!(f.retries().len(), 1);

    // Still stuck after a full window: it is retried again.
    f.advance(LIVENESS);
    assert_eq!(f.dog.tick().await.retried, 1);
    assert_eq!(f.retries().len(), 2);
}

fn assert_retry_valid(env: &Envelope) {
    assert_valid_command("vp.job.retry", env);
}

#[tokio::test]
async fn video_with_live_progress_is_left_alone() {
    let f = fx(LIVENESS * 3);
    f.old_encoding(VID).await;
    f.record_progress().await;
    let r = f.dog.tick().await;
    assert_eq!((r.checked, r.retried, r.skipped_live), (1, 0, 1));
    assert!(f.retries().is_empty());

    // Progress stops: after the window the video counts as orphaned.
    f.advance(LIVENESS + Duration::from_secs(1));
    assert_eq!(f.dog.tick().await.retried, 1);
}

#[tokio::test]
async fn recent_event_other_states_and_queued_are_ignored() {
    let f = fx(LIVENESS * 3);
    let now = *f.now.lock().unwrap();
    f.encode_video(VID, EncodeStatus::Encoding, now - Duration::from_secs(60))
        .await;
    for (n, status) in [
        (1u8, VideoStatus::EncodeQueued),
        (2, VideoStatus::Hashed),
        (3, VideoStatus::Verified),
        (4, VideoStatus::Rejected),
        // The old flow's `ENCODING` is not watched any more: only `encode_status` counts.
        (5, VideoStatus::Encoding),
    ] {
        let corr = format!("01JD7W3K5Q8Z9X2M4N6P8R0T{n}A");
        f.old_video(&corr, status).await;
    }
    // Waiting encodes legitimately last long.
    let queued = *f.now.lock().unwrap() - Duration::from_secs(5_000);
    f.encode_video("01JD7W3K5Q8Z9X2M4N6P8R0T6A", EncodeStatus::Queued, queued)
        .await;
    let r = f.dog.tick().await;
    assert_eq!(r, TickReport::default());
    assert!(f.retries().is_empty());
}

#[tokio::test]
async fn disabled_watchdog_sends_nothing() {
    let f = fx(LIVENESS * 3);
    f.old_encoding(VID).await;
    let cfg: CatalogConfig = serde_json::from_value(
        serde_json::json!({ "stuck_jobs": { "watchdog": { "enabled": false } } }),
    )
    .unwrap();
    f.app.stuck_policy.apply_config(&cfg);
    assert_eq!(f.dog.tick().await, TickReport::default());
    assert!(f.retries().is_empty());
}

#[tokio::test]
async fn nothing_is_retried_while_uptime_is_below_the_window() {
    let f = fx(Duration::from_secs(10));
    f.old_encoding(VID).await;
    assert_eq!(f.dog.tick().await, TickReport::default());
    assert!(f.retries().is_empty());
    // After the catalog has been up long enough the video is picked up.
    f.advance(LIVENESS);
    assert_eq!(f.dog.tick().await.retried, 1);
}

#[tokio::test]
async fn unavailable_publisher_is_not_fatal_and_is_retried_next_round() {
    let f = fx(LIVENESS * 3);
    f.old_encoding(VID).await;
    f.app.publisher.fail.store(true, Ordering::SeqCst);
    let r = f.dog.tick().await;
    assert_eq!((r.checked, r.retried), (1, 0));
    f.app.publisher.fail.store(false, Ordering::SeqCst);
    assert_eq!(f.dog.tick().await.retried, 1);
}
