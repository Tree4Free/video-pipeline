//! Laufende Encodes aus `vp.encode.progress` (nicht persistent).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use tokio::sync::broadcast;
use vp_common::generated::EncodeProgressV1;

use super::Clock;
use crate::db::{Readers, videos};
use crate::progress::{EncodeProgress, ProgressSource};

/// Einträge ohne Meldung verfallen nach dieser Zeit.
pub const EXPIRY: Duration = Duration::from_secs(300);

/// How long `last_seen` is kept for videos that never reported `finish`.
const SEEN_RETENTION: Duration = Duration::from_secs(24 * 3600);

struct Entry {
    progress: EncodeProgress,
    attempt: Option<u64>,
    last_seen: SystemTime,
}

pub struct LiveProgress {
    readers: Arc<Readers>,
    clock: Clock,
    /// ULID → `(videos.id, original_name)`; unbekannte ULIDs werden nicht gecacht.
    resolved: Mutex<HashMap<String, (i64, String)>>,
    entries: Mutex<HashMap<String, Entry>>,
    /// Last progress message per video ULID. Unlike `entries` it survives [`EXPIRY`] (the
    /// watchdog's liveness window is longer) and is only dropped by `finish` or after a day.
    last_seen: Mutex<HashMap<String, SystemTime>>,
    tx: broadcast::Sender<EncodeProgress>,
}

impl LiveProgress {
    pub fn new(readers: Arc<Readers>, clock: Clock) -> Self {
        Self {
            readers,
            clock,
            resolved: Mutex::default(),
            entries: Mutex::default(),
            last_seen: Mutex::default(),
            tx: broadcast::channel(256).0,
        }
    }

    async fn resolve(&self, ulid: &str) -> Option<(i64, String)> {
        if let Some(hit) = self.resolved.lock().expect("lock").get(ulid) {
            return Some(hit.clone());
        }
        let key = ulid.to_owned();
        let found = self
            .readers
            .read(
                move |c| Ok(videos::get_by_correlation(c, &key)?.map(|v| (v.id, v.original_name))),
            )
            .await
            .map_err(|e| tracing::warn!(error = %e, "video lookup for progress failed"))
            .ok()
            .flatten()?;
        self.resolved
            .lock()
            .expect("lock")
            .insert(ulid.to_owned(), found.clone());
        Some(found)
    }

    /// Übernimmt eine Fortschrittsmeldung von `instance`. Unbekannte Videos werden ignoriert.
    pub async fn record(&self, p: &EncodeProgressV1, instance: &str, received_at: SystemTime) {
        let ulid = p.video_id.to_string();
        let Some((video_id, name)) = self.resolve(&ulid).await else {
            tracing::debug!(video_id = %ulid, "progress for unknown video ignored");
            return;
        };
        let attempt = p.attempt.map(|a| a.get());
        let view = {
            let mut entries = self.entries.lock().expect("lock");
            let started_at = match entries.get(&ulid) {
                Some(e) if e.attempt == attempt => e.progress.started_at.clone(),
                _ => {
                    DateTime::<Utc>::from(received_at).to_rfc3339_opts(SecondsFormat::Millis, true)
                }
            };
            let progress = EncodeProgress {
                video_id,
                original_name: Some(name),
                profile: p.profile.to_string(),
                instance: instance.to_owned(),
                percent: p.percent.0,
                fps: p.fps,
                speed: p.speed,
                eta_s: p.eta_s,
                started_at,
            };
            self.last_seen
                .lock()
                .expect("lock")
                .insert(ulid.clone(), received_at);
            entries.insert(
                ulid,
                Entry {
                    progress: progress.clone(),
                    attempt,
                    last_seen: received_at,
                },
            );
            progress
        };
        let _ = self.tx.send(view);
    }

    /// Entfernt den Eintrag (Encode beendet oder fehlgeschlagen).
    pub fn finish(&self, video_ulid: &str) {
        self.entries.lock().expect("lock").remove(video_ulid);
        self.last_seen.lock().expect("lock").remove(video_ulid);
    }

    /// When the last progress message for the video arrived, if any since start or `finish`.
    pub fn last_seen(&self, video_ulid: &str) -> Option<SystemTime> {
        self.last_seen
            .lock()
            .expect("lock")
            .get(video_ulid)
            .copied()
    }

    /// Entfernt Einträge ohne Meldung seit [`EXPIRY`].
    pub fn sweep(&self) {
        let now = (self.clock)();
        self.last_seen.lock().expect("lock").retain(|_, t| {
            now.duration_since(*t)
                .map(|age| age <= SEEN_RETENTION)
                .unwrap_or(true)
        });
        self.entries.lock().expect("lock").retain(|_, e| {
            now.duration_since(e.last_seen)
                .map(|age| age <= EXPIRY)
                .unwrap_or(true)
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EncodeProgress> {
        self.tx.subscribe()
    }
}

impl ProgressSource for LiveProgress {
    fn active(&self) -> Vec<EncodeProgress> {
        let mut out: Vec<_> = self
            .entries
            .lock()
            .expect("lock")
            .values()
            .map(|e| e.progress.clone())
            .collect();
        out.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then(a.video_id.cmp(&b.video_id))
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use ulid::Ulid;
    use vp_common::generated::{Percent, VideoId};

    use crate::db::{self, videos::NewVideo, videos::VideoStatus};

    struct Fx {
        lp: LiveProgress,
        secs: Arc<AtomicU64>,
        ulid: Ulid,
        _writer: db::Writer,
    }

    async fn setup() -> Fx {
        let (writer, readers) = db::open_in_memory(1).unwrap();
        let ulid = Ulid::from_parts(1_700_000_000_000, 7);
        let corr = ulid.to_string();
        writer
            .call(move |conn| {
                videos::insert(
                    conn,
                    &NewVideo {
                        correlation_id: corr,
                        original_name: "a.mkv".into(),
                        origin: "manual".into(),
                        origin_ref: None,
                        status: VideoStatus::Encoding,
                        sha256_original: "x".into(),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                    },
                )
            })
            .await
            .unwrap();
        let secs = Arc::new(AtomicU64::new(1_800_000_000));
        let s = secs.clone();
        let clock: Clock = Arc::new(move || {
            SystemTime::UNIX_EPOCH + Duration::from_secs(s.load(Ordering::SeqCst))
        });
        Fx {
            lp: LiveProgress::new(Arc::new(readers), clock),
            secs,
            ulid,
            _writer: writer,
        }
    }

    fn msg(ulid: Ulid, attempt: u64, percent: f64) -> EncodeProgressV1 {
        EncodeProgressV1 {
            attempt: std::num::NonZeroU64::new(attempt),
            encoded_s: None,
            eta_s: Some(60.0),
            fps: Some(24.0),
            percent: Percent(percent),
            profile: "av1-archive".try_into().unwrap(),
            speed: None,
            video_id: VideoId(ulid.to_string().parse().unwrap()),
        }
    }

    fn at(fx: &Fx) -> SystemTime {
        (fx.lp.clock)()
    }

    #[tokio::test]
    async fn progress_appears_and_finish_removes() {
        let fx = setup().await;
        fx.lp
            .record(&msg(fx.ulid, 1, 10.0), "encoder@nas", at(&fx))
            .await;
        let a = fx.lp.active();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].original_name.as_deref(), Some("a.mkv"));
        assert_eq!(a[0].instance, "encoder@nas");
        assert_eq!(a[0].percent, 10.0);
        fx.lp.finish(&fx.ulid.to_string());
        assert!(fx.lp.active().is_empty());
    }

    #[tokio::test]
    async fn expires_after_five_minutes() {
        let fx = setup().await;
        fx.lp
            .record(&msg(fx.ulid, 1, 10.0), "encoder@nas", at(&fx))
            .await;
        fx.secs.fetch_add(300, Ordering::SeqCst);
        fx.lp.sweep();
        assert_eq!(fx.lp.active().len(), 1);
        fx.secs.fetch_add(1, Ordering::SeqCst);
        fx.lp.sweep();
        assert!(fx.lp.active().is_empty());
    }

    #[tokio::test]
    async fn last_seen_survives_expiry_until_finish() {
        let fx = setup().await;
        let key = fx.ulid.to_string();
        assert_eq!(fx.lp.last_seen(&key), None);
        let received = at(&fx);
        fx.lp
            .record(&msg(fx.ulid, 1, 10.0), "encoder@nas", received)
            .await;
        assert_eq!(fx.lp.last_seen(&key), Some(received));
        // The live entry expires after five minutes, the watchdog's last-seen time does not.
        fx.secs.fetch_add(EXPIRY.as_secs() + 1, Ordering::SeqCst);
        fx.lp.sweep();
        assert!(fx.lp.active().is_empty());
        assert_eq!(fx.lp.last_seen(&key), Some(received));
        fx.lp.finish(&key);
        assert_eq!(fx.lp.last_seen(&key), None);
    }

    #[tokio::test]
    async fn unknown_ulid_is_ignored() {
        let fx = setup().await;
        let other = Ulid::from_parts(1_700_000_000_001, 1);
        fx.lp
            .record(&msg(other, 1, 10.0), "encoder@nas", at(&fx))
            .await;
        assert!(fx.lp.active().is_empty());
    }

    #[tokio::test]
    async fn new_attempt_resets_started_at_same_attempt_keeps_it() {
        let fx = setup().await;
        fx.lp
            .record(&msg(fx.ulid, 1, 10.0), "encoder@nas", at(&fx))
            .await;
        let first = fx.lp.active()[0].started_at.clone();
        fx.secs.fetch_add(20, Ordering::SeqCst);
        fx.lp
            .record(&msg(fx.ulid, 1, 50.0), "encoder@nas", at(&fx))
            .await;
        let same = fx.lp.active()[0].clone();
        assert_eq!(same.started_at, first);
        assert_eq!(same.percent, 50.0);
        fx.lp
            .record(&msg(fx.ulid, 2, 1.0), "encoder@nas", at(&fx))
            .await;
        assert_ne!(fx.lp.active()[0].started_at, first);
    }

    #[tokio::test]
    async fn subscribers_get_updates() {
        let fx = setup().await;
        let mut rx = fx.lp.subscribe();
        fx.lp
            .record(&msg(fx.ulid, 1, 10.0), "encoder@nas", at(&fx))
            .await;
        assert_eq!(rx.try_recv().unwrap().percent, 10.0);
    }
}
