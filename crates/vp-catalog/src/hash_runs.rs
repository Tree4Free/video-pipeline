//! Finished hash jobs per worker, and throughput statistics computed from them.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, params};

use crate::{DbError, time};

/// Runs older than this are removed when a new one is recorded.
pub const RETENTION_DAYS: i64 = 30;

/// One finished hash job.
#[derive(Debug, Clone, PartialEq)]
pub struct NewRun<'a> {
    pub worker_id: &'a str,
    pub video_id: Option<i64>,
    pub ok: bool,
    /// Seconds the worker spent on the job (download and hashing); `None` if unknown.
    pub elapsed_s: Option<f64>,
    /// Parallel jobs the worker ran at most at the time.
    pub parallel: i64,
}

/// Records a finished job; duration and size are taken from the video.
pub fn record(conn: &Connection, run: &NewRun<'_>, now: DateTime<Utc>) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO hash_runs (worker_id, video_id, finished_at, ok, elapsed_s, video_s, \
         size_bytes, parallel) VALUES (?1, ?2, ?3, ?4, ?5, \
         (SELECT duration_s FROM videos WHERE id = ?2), \
         (SELECT size_bytes FROM videos WHERE id = ?2), ?6)",
        params![
            run.worker_id,
            run.video_id,
            time::fmt(now),
            run.ok,
            run.elapsed_s.filter(|e| e.is_finite() && *e >= 0.0),
            run.parallel.max(1)
        ],
    )?;
    conn.execute(
        "DELETE FROM hash_runs WHERE finished_at < ?1",
        [time::fmt(now - Duration::days(RETENTION_DAYS))],
    )?;
    Ok(())
}

/// Throughput over a period.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunStats {
    pub ok: u64,
    pub failed: u64,
    /// Average seconds per video.
    pub avg_seconds: Option<f64>,
    /// Videos per hour while the worker was busy (at least one job running). Parallel jobs
    /// raise it when the machine has room for them.
    pub videos_per_hour: Option<f64>,
    /// Seconds of video hashed per second of busy time.
    pub realtime_factor: Option<f64>,
    /// Megabytes of video per second of busy time.
    pub mb_per_s: Option<f64>,
}

/// Statistics of one worker.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkerStats {
    pub last_day: RunStats,
    pub last_week: RunStats,
    /// Last week, by the parallel jobs the worker ran at the time (ascending).
    pub by_parallel: Vec<(i64, RunStats)>,
}

#[derive(Debug, Clone)]
struct Run {
    finished: DateTime<Utc>,
    ok: bool,
    elapsed_s: Option<f64>,
    video_s: Option<f64>,
    size_bytes: Option<i64>,
    parallel: i64,
}

/// Statistics of the last week per worker id, as of now.
pub fn current(conn: &Connection) -> Result<HashMap<String, WorkerStats>, DbError> {
    stats(conn, Utc::now())
}

/// Statistics of the week before `now` per worker id.
pub fn stats(
    conn: &Connection,
    now: DateTime<Utc>,
) -> Result<HashMap<String, WorkerStats>, DbError> {
    let week_ago = now - Duration::days(7);
    let mut stmt = conn.prepare_cached(
        "SELECT worker_id, finished_at, ok, elapsed_s, video_s, size_bytes, parallel \
         FROM hash_runs WHERE finished_at >= ?1 ORDER BY finished_at",
    )?;
    let rows = stmt.query_map([time::fmt(week_ago)], |r| {
        let finished: String = r.get(1)?;
        Ok((
            r.get::<_, String>(0)?,
            Run {
                finished: time::parse(&finished).unwrap_or(now),
                ok: r.get(2)?,
                elapsed_s: r.get(3)?,
                video_s: r.get(4)?,
                size_bytes: r.get(5)?,
                parallel: r.get(6)?,
            },
        ))
    })?;
    let mut per_worker: HashMap<String, Vec<Run>> = HashMap::new();
    for row in rows {
        let (worker, run) = row?;
        per_worker.entry(worker).or_default().push(run);
    }
    let day_ago = now - Duration::days(1);
    Ok(per_worker
        .into_iter()
        .map(|(worker, runs)| {
            let day: Vec<&Run> = runs.iter().filter(|r| r.finished >= day_ago).collect();
            let week: Vec<&Run> = runs.iter().collect();
            let mut groups: BTreeMap<i64, Vec<&Run>> = BTreeMap::new();
            for r in &runs {
                groups.entry(r.parallel).or_default().push(r);
            }
            let stats = WorkerStats {
                last_day: summarize(&day),
                last_week: summarize(&week),
                by_parallel: groups
                    .into_iter()
                    .map(|(p, runs)| (p, summarize(&runs)))
                    .collect(),
            };
            (worker, stats)
        })
        .collect())
}

fn summarize(runs: &[&Run]) -> RunStats {
    let ok: Vec<&Run> = runs.iter().copied().filter(|r| r.ok).collect();
    let timed: Vec<(&Run, f64)> = ok
        .iter()
        .filter_map(|r| r.elapsed_s.map(|e| (*r, e)))
        .collect();
    let mut stats = RunStats {
        ok: ok.len() as u64,
        failed: (runs.len() - ok.len()) as u64,
        ..RunStats::default()
    };
    if timed.is_empty() {
        return stats;
    }
    let total: f64 = timed.iter().map(|(_, e)| e).sum();
    stats.avg_seconds = Some(total / timed.len() as f64);
    let busy = busy_seconds(timed.iter().map(|(r, e)| (r.finished, *e)));
    if busy > 0.0 {
        stats.videos_per_hour = Some(timed.len() as f64 * 3600.0 / busy);
        let video: f64 = timed.iter().filter_map(|(r, _)| r.video_s).sum();
        if video > 0.0 {
            stats.realtime_factor = Some(video / busy);
        }
        let bytes: i64 = timed.iter().filter_map(|(r, _)| r.size_bytes).sum();
        if bytes > 0 {
            stats.mb_per_s = Some(bytes as f64 / 1_000_000.0 / busy);
        }
    }
    stats
}

/// Length of the union of the intervals `[finished - elapsed, finished]`: the time in which
/// at least one job ran.
fn busy_seconds(runs: impl Iterator<Item = (DateTime<Utc>, f64)>) -> f64 {
    let mut spans: Vec<(f64, f64)> = runs
        .map(|(finished, elapsed)| {
            let end = finished.timestamp_millis() as f64 / 1000.0;
            (end - elapsed.max(0.0), end)
        })
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut total = 0.0;
    let mut current: Option<(f64, f64)> = None;
    for (start, end) in spans {
        match current {
            Some((s, e)) if start <= e => current = Some((s, e.max(end))),
            Some((s, e)) => {
                total += e - s;
                current = Some((start, end));
            }
            None => current = Some((start, end)),
        }
    }
    if let Some((s, e)) = current {
        total += e - s;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    fn run(worker: &str, ok: bool, elapsed: Option<f64>, parallel: i64) -> NewRun<'_> {
        NewRun {
            worker_id: worker,
            video_id: None,
            ok,
            elapsed_s: elapsed,
            parallel,
        }
    }

    #[test]
    fn busy_time_counts_overlaps_once() {
        let t = |s: i64| DateTime::from_timestamp(s, 0).unwrap();
        // Two jobs in parallel (0–100, 50–100) and one later (200–260).
        let busy = busy_seconds([(t(100), 100.0), (t(100), 50.0), (t(260), 60.0)].into_iter());
        assert!((busy - 160.0).abs() < 1e-9, "{busy}");
        assert_eq!(busy_seconds(std::iter::empty()), 0.0);
    }

    #[test]
    fn statistics_per_worker_and_parallelism() {
        let db = Db::open_in_memory().unwrap();
        db.call_blocking(|c| {
            let now = Utc::now();
            // Two parallel jobs of 60 s each that ended together: 2 videos in 60 s busy.
            record(
                c,
                &run("mac", true, Some(60.0), 2),
                now - Duration::hours(2),
            )?;
            record(
                c,
                &run("mac", true, Some(60.0), 2),
                now - Duration::hours(2),
            )?;
            record(c, &run("mac", false, None, 2), now - Duration::hours(1))?;
            // A run with one job, three days ago: only in the week.
            record(c, &run("mac", true, Some(30.0), 1), now - Duration::days(3))?;
            // Too old for the statistics, and pruned at the next insert after 30 days.
            record(c, &run("mac", true, Some(10.0), 1), now - Duration::days(8))?;
            record(c, &run("local", true, Some(10.0), 1), now)?;

            let all = stats(c, now)?;
            let mac = &all["mac"];
            assert_eq!((mac.last_day.ok, mac.last_day.failed), (2, 1));
            assert_eq!(mac.last_day.videos_per_hour, Some(120.0));
            assert_eq!(mac.last_day.avg_seconds, Some(60.0));
            assert_eq!(mac.last_week.ok, 3);
            assert_eq!(mac.last_week.videos_per_hour, Some(3.0 * 3600.0 / 90.0));
            let parallel: Vec<i64> = mac.by_parallel.iter().map(|(p, _)| *p).collect();
            assert_eq!(parallel, [1, 2]);
            assert_eq!(mac.by_parallel[0].1.videos_per_hour, Some(120.0));
            assert_eq!(all["local"].last_day.ok, 1);

            record(
                c,
                &run("x", true, Some(1.0), 1),
                now + Duration::days(RETENTION_DAYS + 1),
            )?;
            let left: i64 = c.query_row("SELECT COUNT(*) FROM hash_runs", [], |r| r.get(0))?;
            assert_eq!(left, 1);
            Ok(())
        })
        .unwrap();
    }
}
