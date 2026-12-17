//! Weighted dispatch of hash jobs.
//!
//! Workers (the local one and remote ones) ask for work with [`Dispatcher::lease`], a
//! long-poll. Which worker gets a ready job:
//!
//! - Only enabled workers with a free slot take jobs.
//! - A worker yields to *live* workers with a higher weight: workers that are polling right
//!   now or polled within [`LIVE_WINDOW`] and still have free slots. It skips as many ready
//!   jobs as those preferred workers can take and may take the rest, so with a backlog every
//!   worker is busy while a single new video goes to the preferred machine.
//! - A job that has been ready for `yield_seconds` may go to any worker, so a preferred
//!   worker that stopped polling cannot starve the queue.
//!
//! Weights, the enabled flag and the concurrency limit are read from the catalog on every
//! attempt, so changes in the UI apply immediately.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::Connection;
use tokio::sync::Notify;
use vp_catalog::jobs::{self, Job, JobKind};
use vp_catalog::{Db, DbError, hash_workers};

/// A worker counts as live this long after its last poll.
pub const LIVE_WINDOW: Duration = Duration::from_secs(3);

/// How many ready jobs one attempt looks at.
const READY_SCAN: usize = 200;

/// Errors of [`Dispatcher::lease`].
#[derive(Debug, thiserror::Error)]
pub enum LeaseError {
    #[error("worker {0} is disabled")]
    Disabled(String),
    #[error("worker {0} is not registered")]
    UnknownWorker(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

#[derive(Debug, Default, Clone)]
struct Liveness {
    /// Lease calls in progress.
    polling: usize,
    last_poll: Option<Instant>,
    /// Concurrency granted at the handshake (`None` = the catalog limit).
    granted: Option<i64>,
}

/// Parameters of one lease call.
#[derive(Debug, Clone, Copy)]
pub struct LeaseParams {
    pub max_jobs: usize,
    pub wait: Duration,
    pub lease: chrono::Duration,
    pub yield_after: chrono::Duration,
    /// Settings revision the worker knows; the call ends early when it changes, so that the
    /// worker hears about the change right away. `None`: do not watch.
    pub settings_rev: Option<i64>,
}

#[derive(Debug)]
pub struct Dispatcher {
    db: Db,
    live: Mutex<HashMap<String, Liveness>>,
    notify: Notify,
}

impl Dispatcher {
    pub fn new(db: Db) -> Self {
        Self {
            db,
            live: Mutex::new(HashMap::new()),
            notify: Notify::new(),
        }
    }

    /// Wakes waiting lease calls, e.g. after a hash job was queued or a slot freed up.
    pub fn wake(&self) {
        self.notify.notify_waiters();
    }

    /// Sets the concurrency granted to a worker for its current session.
    pub fn set_granted(&self, worker: &str, granted: Option<i64>) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.entry(worker.to_owned()).or_default().granted = granted;
    }

    /// Concurrency granted to a worker for its current session, if limited below the catalog.
    pub fn granted(&self, worker: &str) -> Option<i64> {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.get(worker).and_then(|l| l.granted)
    }

    /// Forgets a worker's liveness (session closed).
    pub fn forget(&self, worker: &str) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.remove(worker);
        drop(live);
        self.wake();
    }

    fn snapshot(&self) -> HashMap<String, Liveness> {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn poll_started(&self, worker: &str) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let l = live.entry(worker.to_owned()).or_default();
        l.polling += 1;
        l.last_poll = Some(Instant::now());
    }

    fn poll_ended(&self, worker: &str) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = live.get_mut(worker) {
            l.polling = l.polling.saturating_sub(1);
            l.last_poll = Some(Instant::now());
        }
    }

    /// Waits up to `params.wait` for hash jobs for `worker` and leases them.
    pub async fn lease(&self, worker: &str, params: LeaseParams) -> Result<Vec<Job>, LeaseError> {
        self.poll_started(worker);
        let result = self.lease_loop(worker, params).await;
        self.poll_ended(worker);
        result
    }

    async fn lease_loop(&self, worker: &str, params: LeaseParams) -> Result<Vec<Job>, LeaseError> {
        let deadline = tokio::time::Instant::now() + params.wait;
        loop {
            // Register for wake-ups before looking, so a wake between the attempt and the
            // wait is not lost.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let live = self.snapshot();
            let me = worker.to_owned();
            let jobs = self.db.call(move |c| attempt(c, &me, &live, params)).await;
            let jobs = match jobs {
                Ok(Some(jobs)) => jobs,
                Ok(None) => return Ok(Vec::new()),
                Err(DbError::NotFound(_)) => return Err(LeaseError::UnknownWorker(worker.into())),
                Err(DbError::Conflict(_)) => return Err(LeaseError::Disabled(worker.into())),
                Err(e) => return Err(e.into()),
            };
            if !jobs.is_empty() {
                return Ok(jobs);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(Vec::new());
            }
            // Re-check at least every second: jobs become ready by time (backoff, yield).
            let tick = (deadline - now).min(Duration::from_secs(1));
            tokio::select! {
                () = &mut notified => {}
                () = tokio::time::sleep(tick) => {}
            }
        }
    }
}

/// One dispatch attempt inside a database call. `None` when the worker's settings changed.
///
/// Errors: `NotFound` for an unknown worker, `Conflict` for a disabled one.
fn attempt(
    conn: &mut Connection,
    me: &str,
    live: &HashMap<String, Liveness>,
    params: LeaseParams,
) -> Result<Option<Vec<Job>>, DbError> {
    let now = Utc::now();
    let workers = hash_workers::list(conn)?;
    let mine = workers
        .iter()
        .find(|w| w.id == me)
        .ok_or_else(|| DbError::NotFound(format!("worker {me}")))?;
    if !mine.enabled {
        return Err(DbError::Conflict(format!("worker {me} is disabled")));
    }
    if params.settings_rev.is_some_and(|r| r != mine.settings_rev) {
        return Ok(None);
    }

    let mut running: HashMap<String, i64> = HashMap::new();
    for job in jobs::running(conn, Some(JobKind::Hash))? {
        if let Some(owner) = job.lease_owner {
            *running.entry(owner).or_default() += 1;
        }
    }
    let limit = |id: &str, catalog_limit: i64| {
        live.get(id)
            .and_then(|l| l.granted)
            .map_or(catalog_limit, |g| g.min(catalog_limit))
    };
    let free = |id: &str, catalog_limit: i64| {
        (limit(id, catalog_limit) - running.get(id).copied().unwrap_or(0)).max(0)
    };

    let my_free = free(me, mine.max_concurrent).min(params.max_jobs as i64);
    if my_free == 0 {
        return Ok(Some(Vec::new()));
    }

    // Slots of live, enabled workers with a higher weight: jobs reserved for them.
    let reserved: i64 = workers
        .iter()
        .filter(|w| w.id != me && w.enabled && w.weight > mine.weight)
        .filter(|w| {
            live.get(&w.id).is_some_and(|l| {
                l.polling > 0 || l.last_poll.is_some_and(|t| t.elapsed() < LIVE_WINDOW)
            })
        })
        .map(|w| free(&w.id, w.max_concurrent))
        .sum();

    let ready = jobs::ready(conn, JobKind::Hash, now, READY_SCAN)?;
    let mut claimed = Vec::new();
    for (index, job) in ready.into_iter().enumerate() {
        if claimed.len() as i64 >= my_free {
            break;
        }
        let ready_since = job.run_after.max(job.created_at);
        let overdue = now - ready_since >= params.yield_after;
        if (index as i64) < reserved && !overdue {
            continue;
        }
        match jobs::claim_job(conn, job.id, me, params.lease, now) {
            Ok(job) => claimed.push(job),
            Err(DbError::Conflict(_)) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(Some(claimed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vp_catalog::jobs::NewJob;
    use vp_catalog::videos::{self, NewVideo, Origin};

    fn params(max_jobs: usize) -> LeaseParams {
        LeaseParams {
            max_jobs,
            wait: Duration::from_millis(0),
            lease: chrono::Duration::seconds(60),
            yield_after: chrono::Duration::seconds(3600),
            settings_rev: None,
        }
    }

    async fn setup(jobs_count: usize) -> Db {
        let db = Db::open_in_memory().unwrap();
        db.call(move |c| {
            hash_workers::ensure_local(c, 1)?;
            hash_workers::insert_remote(c, "mac", "Mac", "t", 80, 2)?;
            for i in 0..jobs_count {
                let v = videos::insert(
                    c,
                    &NewVideo {
                        origin: Origin::Import,
                        original_name: format!("{i}.mp4"),
                        inbox_relpath: None,
                        path: None,
                    },
                )?;
                jobs::enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
            }
            Ok(())
        })
        .await
        .unwrap();
        // Jobs are stamped with the wall clock; make sure they are ready.
        tokio::time::sleep(Duration::from_millis(5)).await;
        db
    }

    #[tokio::test]
    async fn preferred_worker_gets_a_single_job() {
        let db = setup(1).await;
        let d = Dispatcher::new(db);
        // The Mac (weight 80) is polling; the local worker (weight 50) must yield.
        d.poll_started("mac");
        assert!(d.lease("local", params(1)).await.unwrap().is_empty());
        let got = d.lease("mac", params(4)).await.unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].lease_owner.as_deref(), Some("mac"));
    }

    #[tokio::test]
    async fn backlog_is_shared() {
        let db = setup(5).await;
        let d = Dispatcher::new(db);
        d.poll_started("mac");
        // Mac has 2 free slots: local skips 2 jobs and takes the next one.
        let local = d.lease("local", params(1)).await.unwrap();
        assert_eq!(local.len(), 1);
        let mac = d.lease("mac", params(10)).await.unwrap();
        assert_eq!(mac.len(), 2, "limited by max_concurrent");
        // Mac is full now, so it reserves nothing; local is full as well.
        assert!(d.lease("local", params(1)).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn idle_preferred_worker_does_not_block() {
        let db = setup(1).await;
        let d = Dispatcher::new(db);
        // Mac never polled: local takes the job right away.
        assert_eq!(d.lease("local", params(1)).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn overdue_jobs_go_to_anyone() {
        let db = setup(1).await;
        let d = Dispatcher::new(db);
        d.poll_started("mac");
        let p = LeaseParams {
            yield_after: chrono::Duration::zero(),
            ..params(1)
        };
        assert_eq!(d.lease("local", p).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn granted_concurrency_limits_and_disabled_workers_are_refused() {
        let db = setup(3).await;
        let d = Dispatcher::new(db.clone());
        d.set_granted("mac", Some(1));
        assert_eq!(d.lease("mac", params(10)).await.unwrap().len(), 1);
        db.call(|c| hash_workers::update_settings(c, "mac", Some(false), None, None, None))
            .await
            .unwrap();
        assert!(matches!(
            d.lease("mac", params(1)).await,
            Err(LeaseError::Disabled(_))
        ));
        assert!(matches!(
            d.lease("ghost", params(1)).await,
            Err(LeaseError::UnknownWorker(_))
        ));
    }

    #[tokio::test]
    async fn long_poll_wakes_up_for_new_jobs() {
        let db = setup(0).await;
        let d = std::sync::Arc::new(Dispatcher::new(db.clone()));
        let waiter = {
            let d = d.clone();
            tokio::spawn(async move {
                d.lease(
                    "local",
                    LeaseParams {
                        wait: Duration::from_secs(10),
                        ..params(1)
                    },
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        db.call(|c| {
            let v = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Import,
                    original_name: "late.mp4".into(),
                    inbox_relpath: None,
                    path: None,
                },
            )?;
            jobs::enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))
        })
        .await
        .unwrap();
        d.wake();
        let got = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("woke up")
            .unwrap()
            .unwrap();
        assert_eq!(got.len(), 1);
    }

    #[tokio::test]
    async fn a_settings_change_ends_the_long_poll() {
        let db = setup(0).await;
        let d = std::sync::Arc::new(Dispatcher::new(db.clone()));
        let rev = db
            .call(|c| hash_workers::get(c, "mac"))
            .await
            .unwrap()
            .settings_rev;
        let started = tokio::time::Instant::now();
        let poll = {
            let d = d.clone();
            tokio::spawn(async move {
                d.lease(
                    "mac",
                    LeaseParams {
                        wait: Duration::from_secs(10),
                        settings_rev: Some(rev),
                        ..params(1)
                    },
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        db.call(|c| hash_workers::update_settings(c, "mac", None, None, Some(5), None))
            .await
            .unwrap();
        d.wake();
        assert!(poll.await.unwrap().unwrap().is_empty());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
