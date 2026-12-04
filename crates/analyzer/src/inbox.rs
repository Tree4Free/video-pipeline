//! Inbox-Übernahmeschleife: nimmt stabile Dateien vom Watcher, übernimmt sie und wiederholt
//! fehlgeschlagene Versuche mit Backoff (statt sie bis zum Neustart liegen zu lassen).
//!
//! Die Schleife kennt kein NATS und ist über [`Emit`] und [`ProbeRunner`] testbar.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use vp_common::pause::PauseGate;
use vp_common::probe::ProbeRunner;

use crate::ingest::perm::FsFacts;
use crate::ingest::{
    Begun, Emit, IngestError, IngestInput, IngestOutcome, Ingestor, PermissionDenied, error_chain,
};
use crate::watcher::StableFile;

/// Heartbeat-Grund: Proben warten auf ffprobe.
pub const REASON_PROBE_DEFER: &str = "probe_defer";
/// Heartbeat-Grund: Quelle liegt auf einem anderen Dateisystem als `work/`.
pub const REASON_CROSS_DEVICE: &str = "cross_device";
/// Heartbeat-Grund: Inbox-Dateien warten auf einen erneuten Versuch.
pub const REASON_INBOX_RETRY: &str = "inbox_retry";
/// Heartbeat-Grund: Inbox-Dateien lassen sich dauerhaft nicht übernehmen (kein Wiederholen).
pub const REASON_INBOX_FAILED: &str = "inbox_failed";
/// Heartbeat-Grund: Inbox-Dateien lassen sich wegen fehlender Rechte nicht übernehmen (#418).
pub const REASON_INBOX_PERMISSION: &str = "inbox_permission";
/// Heartbeat-Grund: der Inbox-Watcher ist ausgefallen.
pub const REASON_WATCHER: &str = "watcher";

/// Sammelt die Gründe für `degraded` je Schlüssel und meldet sie zusammengeführt
/// (`"; "`-getrennt) an die Senke, damit sich unabhängige Gründe nicht überschreiben.
pub struct DegradedReasons {
    reasons: Mutex<BTreeMap<&'static str, String>>,
    sink: Box<dyn Fn(Option<String>) + Send + Sync>,
}

impl DegradedReasons {
    pub fn new(sink: impl Fn(Option<String>) + Send + Sync + 'static) -> Self {
        Self {
            reasons: Mutex::new(BTreeMap::new()),
            sink: Box::new(sink),
        }
    }

    /// Setzt (`Some`) oder hebt auf (`None`) den Grund zu `key`.
    pub fn set(&self, key: &'static str, reason: Option<String>) {
        let mut reasons = self.reasons.lock().unwrap();
        match reason {
            Some(r) => reasons.insert(key, r),
            None => reasons.remove(key),
        };
        let text = Self::join(&reasons);
        (self.sink)(text);
    }

    /// Aktueller zusammengeführter Text, `None` ohne aktive Gründe.
    pub fn text(&self) -> Option<String> {
        Self::join(&self.reasons.lock().unwrap())
    }

    fn join(reasons: &BTreeMap<&'static str, String>) -> Option<String> {
        (!reasons.is_empty()).then(|| reasons.values().cloned().collect::<Vec<_>>().join("; "))
    }
}

/// Was beim nächsten Versuch zu tun ist.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    /// `begin` ist gescheitert (Datei liegt noch in der Inbox).
    Source(StableFile),
    /// Marker steht, `resume_one` ist gescheitert.
    Video(String),
}

impl Item {
    /// Unique key per retry entry (a file before `begin`, a video after it).
    fn key(&self) -> String {
        match self {
            Item::Source(f) => format!("s:{}", f.path.display()),
            Item::Video(id) => format!("v:{id}"),
        }
    }

    fn label(&self) -> String {
        match self {
            Item::Source(f) => f.inbox_relpath.clone(),
            Item::Video(id) => id.clone(),
        }
    }
}

/// Maximum detail lines per summary window; further failures are only counted.
const MAX_DETAIL_LINES: usize = 5;
/// Minimum interval between `degraded` updates (except for transitions).
const REPORT_INTERVAL: Duration = Duration::from_secs(5);
/// Longest cause text in heartbeat and summary.
const CAUSE_MAX_CHARS: usize = 200;
/// Longest permission diagnosis in the `degraded` text (the hint sits at the end).
const PERMISSION_TEXT_MAX_CHARS: usize = 800;
/// A permission problem in the same folder is logged again after this long (reminder).
pub const PERMISSION_RELOG: Duration = Duration::from_secs(3600);

/// Backoff `base` scaled by a factor `r` in `[0, 1]` mapped to `0.8..=1.2` (avoids waves).
pub fn jittered(base: Duration, r: f64) -> Duration {
    base.mul_f64(0.8 + 0.4 * r.clamp(0.0, 1.0))
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

struct Retry {
    item: Item,
    attempts: usize,
}

/// Retry entries ordered by due time; one entry per file/video, all operations O(log n).
#[derive(Default)]
pub struct RetryQueue {
    by_key: HashMap<String, (Instant, u64)>,
    order: BTreeMap<(Instant, u64), Retry>,
    seq: u64,
}

impl RetryQueue {
    fn len(&self) -> usize {
        self.order.len()
    }

    fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    fn contains(&self, item: &Item) -> bool {
        self.by_key.contains_key(&item.key())
    }

    fn insert(&mut self, item: Item, attempts: usize, due: Instant) {
        if let Some(old) = self.by_key.remove(&item.key()) {
            self.order.remove(&old);
        }
        self.seq += 1;
        let slot = (due, self.seq);
        self.by_key.insert(item.key(), slot);
        self.order.insert(slot, Retry { item, attempts });
    }

    /// Makes the entry for `key` due at `due` (keeps its attempts); `false` if not queued.
    fn reschedule(&mut self, key: &str, due: Instant) -> bool {
        let Some(old) = self.by_key.remove(key) else {
            return false;
        };
        let Some(retry) = self.order.remove(&old) else {
            return false;
        };
        self.insert(retry.item, retry.attempts, due);
        true
    }

    fn next_due(&self) -> Option<Instant> {
        self.order.keys().next().map(|(due, _)| *due)
    }

    fn pop_first(&mut self) -> Option<Retry> {
        let (_, retry) = self.order.pop_first()?;
        self.by_key.remove(&retry.item.key());
        Some(retry)
    }
}

/// Summary of one window, see [`FailureDigest::flush`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub failed: usize,
    pub suppressed: usize,
    pub top_kind: &'static str,
    pub top_cause: String,
    pub example: String,
}

/// Limits detail log lines per window and collects what to summarise afterwards.
#[derive(Default)]
pub struct FailureDigest {
    failed: usize,
    logged: usize,
    kinds_logged: HashSet<&'static str>,
    causes: HashMap<(&'static str, String), usize>,
    example: Option<String>,
}

impl FailureDigest {
    /// Counts a failure; `true` if it gets its own detail line (max 5 per window, plus the
    /// first of every kind not yet seen in the window).
    pub fn record(&mut self, label: &str, kind: &'static str, cause: &str) -> bool {
        self.failed += 1;
        self.example.get_or_insert_with(|| label.to_owned());
        *self
            .causes
            .entry((kind, truncate(cause, CAUSE_MAX_CHARS)))
            .or_default() += 1;
        let new_kind = self.kinds_logged.insert(kind);
        if new_kind || self.logged < MAX_DETAIL_LINES {
            self.logged += 1;
            true
        } else {
            false
        }
    }

    /// Ends the window: summary if anything failed, then resets.
    pub fn flush(&mut self) -> Option<Summary> {
        let digest = std::mem::take(self);
        if digest.failed == 0 {
            return None;
        }
        let ((top_kind, top_cause), _) = digest
            .causes
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))?;
        Some(Summary {
            failed: digest.failed,
            suppressed: digest.failed.saturating_sub(digest.logged),
            top_kind,
            top_cause,
            example: digest.example.unwrap_or_default(),
        })
    }
}

struct PermEntry {
    items: HashSet<String>,
    example: String,
    logged_at: Instant,
}

/// Tracks items blocked by permissions per `throttle_key` (operation, folder, errno): one log
/// line per key, and the remaining items of a folder can be retried once one gets through.
#[derive(Default)]
pub struct PermissionTracker {
    by_key: HashMap<String, PermEntry>,
    item_key: HashMap<String, String>,
}

/// What [`PermissionTracker::resolve`] found out.
#[derive(Debug, PartialEq, Eq)]
pub struct Resolved {
    pub throttle_key: String,
    /// Items of the same folder/cause that are still blocked.
    pub remaining: Vec<String>,
}

impl PermissionTracker {
    /// Registers `item` (moving it from `old_item` if its key changed); `true` if this
    /// failure should get its own log line (first for the key, or reminder after
    /// [`PERMISSION_RELOG`]).
    pub fn record(
        &mut self,
        old_item: &str,
        item: &str,
        throttle_key: &str,
        example: &str,
        now: Instant,
    ) -> bool {
        // Detach the item(s) but keep emptied entries until the new one is in (no re-log when
        // a file turns into a video marker in the same folder).
        let mut touched = Vec::new();
        for k in [old_item, item] {
            if let Some(tk) = self.item_key.remove(k) {
                if let Some(e) = self.by_key.get_mut(&tk) {
                    e.items.remove(k);
                }
                touched.push(tk);
            }
        }
        let first = !self.by_key.contains_key(throttle_key);
        self.item_key
            .insert(item.to_owned(), throttle_key.to_owned());
        let entry = self
            .by_key
            .entry(throttle_key.to_owned())
            .or_insert_with(|| PermEntry {
                items: HashSet::new(),
                example: String::new(),
                logged_at: now,
            });
        entry.items.insert(item.to_owned());
        entry.example = example.to_owned();
        for tk in touched {
            if tk != throttle_key && self.by_key.get(&tk).is_some_and(|e| e.items.is_empty()) {
                self.by_key.remove(&tk);
            }
        }
        let Some(entry) = self.by_key.get_mut(throttle_key) else {
            return true;
        };
        if first || now.duration_since(entry.logged_at) >= PERMISSION_RELOG {
            entry.logged_at = now;
            true
        } else {
            false
        }
    }

    /// Forgets `item` silently (it failed otherwise or was discarded).
    pub fn drop_item(&mut self, item: &str) {
        if let Some(tk) = self.item_key.remove(item)
            && let Some(e) = self.by_key.get_mut(&tk)
        {
            e.items.remove(item);
            if e.items.is_empty() {
                self.by_key.remove(&tk);
            }
        }
    }

    /// `item` succeeded: `Some` if it had been blocked.
    pub fn resolve(&mut self, item: &str) -> Option<Resolved> {
        let tk = self.item_key.get(item)?.clone();
        self.drop_item(item);
        let remaining = self
            .by_key
            .get(&tk)
            .map(|e| e.items.iter().cloned().collect())
            .unwrap_or_default();
        Some(Resolved {
            throttle_key: tk,
            remaining,
        })
    }

    pub fn items(&self) -> usize {
        self.item_key.len()
    }

    pub fn folders(&self) -> usize {
        self.by_key.len()
    }

    fn example(&self) -> Option<&str> {
        self.by_key.values().map(|e| e.example.as_str()).min()
    }
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
struct Counters {
    done: usize,
    rejected: usize,
    deferred: usize,
    ignored: usize,
}

struct LastCause {
    kind: &'static str,
    cause: String,
    label: String,
}

struct State {
    queue: RetryQueue,
    digest: FailureDigest,
    counters: Counters,
    reported: Counters,
    /// NATS outage: intake and retries pause until this time, then one probe attempt.
    hold: Option<Instant>,
    nats_failures: usize,
    failed_permanent: usize,
    last: Option<LastCause>,
    perm: PermissionTracker,
    permanent_example: Option<(String, String)>,
    shown: Option<String>,
    last_report: Option<Instant>,
}

impl State {
    fn new() -> Self {
        Self {
            queue: RetryQueue::default(),
            digest: FailureDigest::default(),
            counters: Counters::default(),
            reported: Counters::default(),
            hold: None,
            nats_failures: 0,
            failed_permanent: 0,
            last: None,
            perm: PermissionTracker::default(),
            permanent_example: None,
            shown: None,
            last_report: None,
        }
    }

    fn success(&mut self, outcome: &IngestOutcome, key: &str) {
        if let Some(r) = self.perm.resolve(key) {
            if r.remaining.is_empty() {
                let mut parts = r.throttle_key.splitn(3, '|');
                let (op, folder) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                tracing::info!(op, folder, "inbox permission problem resolved");
            }
            // The folder works again: bring its other files forward (one per loop pass).
            let now = Instant::now();
            for k in &r.remaining {
                self.queue.reschedule(k, now);
            }
        }
        match outcome {
            IngestOutcome::Done { .. } => self.counters.done += 1,
            IngestOutcome::Rejected { .. } => self.counters.rejected += 1,
            IngestOutcome::Deferred { .. } => self.counters.deferred += 1,
            IngestOutcome::Ignored => self.counters.ignored += 1,
        }
        self.settle(false);
    }

    /// An attempt got further than NATS (or succeeded): the outage hold ends.
    fn settle(&mut self, nats_failed: bool) {
        if nats_failed {
            return;
        }
        self.nats_failures = 0;
        if self.hold.take().is_some() {
            tracing::info!("inbox resumed after NATS recovered");
        }
    }

    fn failure<F, G>(
        &mut self,
        old_key: &str,
        item: Item,
        prior: usize,
        e: &IngestError,
        cfg: &InboxLoop<F, G>,
    ) {
        let label = item.label();
        let cause = error_chain(e);
        let kind = e.kind();
        self.settle(e.is_nats_outage());
        if let Some(p) = e.permission() {
            self.permission_failure(old_key, item, prior, p, &cause, cfg);
            return;
        }
        self.perm.drop_item(old_key);
        if e.is_permanent() {
            tracing::error!(
                inbox_relpath = %label, kind, error = %cause,
                "inbox ingest failed permanently, not retried"
            );
            self.failed_permanent += 1;
            self.permanent_example
                .get_or_insert_with(|| (label, truncate(&cause, CAUSE_MAX_CHARS)));
            self.report(cfg, true);
            return;
        }
        let attempts = prior + 1;
        let wait = backoff_for(&cfg.backoff, attempts);
        let wait = jittered(wait, rand::random::<f64>());
        if self.digest.record(&label, kind, &cause) {
            tracing::error!(
                inbox_relpath = %label,
                attempt = attempts,
                retry_in_s = wait.as_secs_f64(),
                kind,
                error = %cause,
                "inbox ingest failed, will retry"
            );
        }
        let outage = e.is_nats_outage();
        if outage {
            self.nats_failures += 1;
            let hold = jittered(
                backoff_for(&cfg.backoff, self.nats_failures),
                rand::random(),
            );
            self.hold = Some(Instant::now() + hold);
            tracing::warn!(
                kind,
                error = %cause,
                retry_in_s = hold.as_secs_f64(),
                "inbox paused: NATS publish failing"
            );
        }
        self.last = Some(LastCause {
            kind,
            cause: truncate(&cause, CAUSE_MAX_CHARS),
            label,
        });
        self.queue.insert(item, attempts, Instant::now() + wait);
        self.report(cfg, outage || self.queue.len() == 1);
    }

    /// Permission errors: one log line per folder/cause, own (slower) retry policy, own
    /// `degraded` reason.
    fn permission_failure<F, G>(
        &mut self,
        old_key: &str,
        item: Item,
        prior: usize,
        p: &PermissionDenied,
        cause: &str,
        cfg: &InboxLoop<F, G>,
    ) {
        let label = item.label();
        let attempts = prior + 1;
        let wait = jittered(
            backoff_for(&cfg.permission_backoff, attempts),
            rand::random::<f64>(),
        );
        // Counted for the window summary only (`top_kind=permission`); no detail line.
        let _ = self.digest.record(&label, "permission", cause);
        let example = truncate(cause, PERMISSION_TEXT_MAX_CHARS);
        let log = self.perm.record(
            old_key,
            &item.key(),
            &p.throttle_key(),
            &example,
            Instant::now(),
        );
        if log {
            let fact =
                |f: Option<&FsFacts>| f.map(|f| (f.uid, f.gid, format!("{:04o}", f.perm_bits())));
            let (file_uid, file_gid, file_mode) = fact(p.file.as_ref()).unwrap_or_default();
            let parent = p.parent.as_ref().map(|(d, f)| (d, f));
            tracing::error!(
                inbox_relpath = %label,
                op = p.op.as_str(),
                from = %p.from.display(),
                to = p.to.as_ref().map(|t| t.display().to_string()).unwrap_or_default(),
                errno = p.errno.unwrap_or_default(),
                file_uid, file_gid, file_mode,
                parent = parent.map(|(d, _)| d.display().to_string()).unwrap_or_default(),
                parent_uid = parent.map(|(_, f)| f.uid).unwrap_or_default(),
                parent_gid = parent.map(|(_, f)| f.gid).unwrap_or_default(),
                parent_mode = parent.map(|(_, f)| format!("{:04o}", f.perm_bits())).unwrap_or_default(),
                parent_acl = parent.map(|(_, f)| format!("{:?}", f.acl)).unwrap_or_default(),
                target_parent_mode = p
                    .target_parent
                    .as_ref()
                    .map(|(_, f)| format!("{:04o}", f.perm_bits()))
                    .unwrap_or_default(),
                process_uid = p.process.uid,
                process_gid = p.process.gid,
                process_groups = ?p.process.groups,
                hint = %p.hint,
                retry_in_s = wait.as_secs_f64(),
                "inbox ingest blocked by file permissions"
            );
        }
        self.queue.insert(item, attempts, Instant::now() + wait);
        self.report(cfg, log);
    }

    /// Updates the `degraded` reasons; throttled to one change per [`REPORT_INTERVAL`] except
    /// for transitions (`force`).
    fn report<F, G>(&mut self, cfg: &InboxLoop<F, G>, force: bool) {
        let blocked = self.perm.items().min(self.queue.len());
        let other = self.queue.len() - blocked;
        let permission = (blocked > 0).then(|| {
            let mins = cfg
                .permission_backoff
                .last()
                .map_or(10, |d| d.as_secs().div_ceil(60));
            format!(
                "{blocked} Inbox-Datei(en) in {} Ordner(n) wegen fehlender Rechte nicht übernehmbar, nächster Versuch spätestens in {mins} min; z. B. {}",
                self.perm.folders(),
                self.perm.example().unwrap_or_default()
            )
        });
        let retry = (other > 0).then(|| {
            let mut text = format!("{other} Inbox-Datei(en) warten auf erneuten Versuch");
            if let Some(l) = &self.last {
                text.push_str(&format!(
                    "; letzte Ursache ({}): {} (z. B. {})",
                    l.kind, l.cause, l.label
                ));
            }
            if self.hold.is_some() {
                text.push_str("; Inbox angehalten bis NATS wieder antwortet");
            }
            text
        });
        let failed = (self.failed_permanent > 0).then(|| {
            let (path, cause) = self.permanent_example.clone().unwrap_or_default();
            format!(
                "{} Inbox-Datei(en) nicht übernehmbar, z. B. {path}: {cause}",
                self.failed_permanent
            )
        });
        let key = format!("{retry:?}|{failed:?}|{permission:?}");
        if self.shown.as_deref() == Some(&key) {
            return;
        }
        let now = Instant::now();
        let due = self
            .last_report
            .is_none_or(|t| now.duration_since(t) >= REPORT_INTERVAL);
        let transition = retry.is_none() || permission.is_none() || self.shown.is_none();
        if !(force || due || transition) {
            return;
        }
        cfg.reasons.set(REASON_INBOX_RETRY, retry);
        cfg.reasons.set(REASON_INBOX_FAILED, failed);
        cfg.reasons.set(REASON_INBOX_PERMISSION, permission);
        self.shown = Some(key);
        self.last_report = Some(now);
    }

    fn on_tick<F, G>(&mut self, cfg: &InboxLoop<F, G>) {
        if let Some(s) = self.digest.flush() {
            tracing::error!(
                failed = s.failed,
                suppressed = s.suppressed,
                pending = self.queue.len(),
                top_kind = s.top_kind,
                top_cause = %s.top_cause,
                example = %s.example,
                "inbox ingest failures in the last window"
            );
        }
        if !self.queue.is_empty() || self.counters != self.reported {
            tracing::info!(
                done = self.counters.done,
                rejected = self.counters.rejected,
                deferred = self.counters.deferred,
                pending_retry = self.queue.len(),
                failed_permanent = self.failed_permanent,
                "inbox progress"
            );
            self.reported = self.counters;
        }
        self.report(cfg, false);
    }
}

fn backoff_for(backoff: &[Duration], attempts: usize) -> Duration {
    backoff
        .get(
            attempts
                .saturating_sub(1)
                .min(backoff.len().saturating_sub(1)),
        )
        .copied()
        .unwrap_or(Duration::from_secs(30))
}

/// Einstellungen und Rückrufe der Schleife.
pub struct InboxLoop<F, G> {
    /// Wartezeiten zwischen Versuchen; danach bleibt es bei der letzten.
    pub backoff: Vec<Duration>,
    /// Wartezeiten bei Rechtefehlern; das Intervall wird gedeckelt (letzter Wert), die Zahl
    /// der Versuche nicht, damit eine Rechtekorrektur ohne Neustart greift.
    pub permission_backoff: Vec<Duration>,
    /// Fenster für Fehler-Zusammenfassung und Fortschrittszeile (Produktion 60 s).
    pub summary_window: Duration,
    pub reasons: Arc<DegradedReasons>,
    pub shutdown: CancellationToken,
    /// Ergebnis eines abgeschlossenen Versuchs (z. B. `Deferred` behandeln).
    pub on_outcome: F,
    /// Nebenwirkung je gescheitertem Versuch (Name, Fehler); loggt nicht, das tut die Schleife.
    pub on_error: G,
}

/// Übernimmt Dateien aus `rx`, bis Shutdown ist. Fehlgeschlagene Versuche werden wiederholt.
///
/// Gedrosselt wird so: Der Ingest selbst läuft seriell (`Ingestor`; SHA-256 und `rename`
/// sind I/O-gebunden), der Zulauf ist durch den Kanal und dessen Gegendruck auf den Watcher
/// begrenzt, je Schleifendurchlauf wird höchstens ein Wiederholungsversuch gemacht, und ein
/// NATS-Ausfall hält Zulauf und Wiederholungen an, bis ein Probeversuch gelingt. Die Wartezeiten
/// haben Jitter, damit nicht alle Einträge gleichzeitig fällig werden.
pub async fn run_inbox_loop<E, P, F, G>(
    mut rx: mpsc::Receiver<StableFile>,
    ingestor: Arc<Ingestor<E, P>>,
    mut gate: PauseGate,
    cfg: InboxLoop<F, G>,
) where
    E: Emit,
    P: ProbeRunner,
    F: Fn(IngestOutcome),
    G: Fn(&str, &IngestError),
{
    let mut st = State::new();
    let window = cfg.summary_window.max(Duration::from_millis(1));
    let mut tick = tokio::time::interval_at(Instant::now() + window, window);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut closed = false;
    loop {
        if gate.is_paused() {
            tracing::info!("analyzer paused, inbox file waits");
            tokio::select! {
                () = gate.wait_until_running() => {}
                () = cfg.shutdown.cancelled() => return,
            }
        }
        // While an NATS outage holds the inbox, no new files are taken (backpressure to the
        // watcher through the bounded channel); a hold without queued retries cannot occur.
        let held = st.hold.is_some() && !st.queue.is_empty();
        let wake = st
            .queue
            .next_due()
            .map(|due| st.hold.map_or(due, |h| due.max(h)));
        tokio::select! {
            file = rx.recv(), if !closed && !held => match file {
                Some(file) => {
                    let item = Item::Source(file);
                    if st.queue.contains(&item) {
                        tracing::debug!(inbox_relpath = %item.label(), "inbox file already queued for retry");
                        continue;
                    }
                    let key = item.key();
                    match attempt(item, &ingestor, &cfg).await {
                        Ok(outcome) => {
                            st.success(&outcome, &key);
                            (cfg.on_outcome)(outcome);
                        }
                        Err((next, e)) => st.failure(&key, next, 0, &e, &cfg),
                    }
                }
                None => {
                    closed = true;
                    if !cfg.shutdown.is_cancelled() {
                        tracing::error!("inbox watcher stopped unexpectedly");
                        cfg.reasons
                            .set(REASON_WATCHER, Some("Inbox-Watcher ausgefallen".into()));
                    }
                }
            },
            () = async {
                match wake {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                if gate.is_paused() {
                    continue;
                }
                // One retry per iteration so `rx`, pause and shutdown stay responsive.
                if let Some(retry) = st.queue.pop_first() {
                    let key = retry.item.key();
                    match attempt(retry.item, &ingestor, &cfg).await {
                        Ok(outcome) => {
                            st.success(&outcome, &key);
                            (cfg.on_outcome)(outcome);
                        }
                        Err((next, e)) => st.failure(&key, next, retry.attempts, &e, &cfg),
                    }
                }
                let force = st.queue.is_empty();
                st.report(&cfg, force);
            }
            _ = tick.tick() => st.on_tick(&cfg),
            () = cfg.shutdown.cancelled() => return,
        }
    }
}

/// Ein Versuch. Bei einem Fehler kommt zurück, was erneut zu versuchen ist: nach einem
/// geglückten `begin` ist das der Marker (`Video`), damit kein zweiter Marker entsteht.
async fn attempt<E, P, F, G>(
    item: Item,
    ingestor: &Ingestor<E, P>,
    cfg: &InboxLoop<F, G>,
) -> Result<IngestOutcome, (Item, IngestError)>
where
    E: Emit,
    P: ProbeRunner,
    F: Fn(IngestOutcome),
    G: Fn(&str, &IngestError),
{
    let label = item.label();
    let (result, next) = match item {
        Item::Source(file) => match ingestor.begin(IngestInput::Inbox(file.clone())).await {
            Ok(Begun::Started { video_id }) => {
                (ingestor.resume_one(&video_id).await, Item::Video(video_id))
            }
            Ok(Begun::Ignored) => (Ok(IngestOutcome::Ignored), Item::Source(file)),
            Err(e) => (Err(e), Item::Source(file)),
        },
        Item::Video(id) => (ingestor.resume_one(&id).await, Item::Video(id)),
    };
    result.map_err(|e| {
        (cfg.on_error)(&label, &e);
        (next, e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_stays_within_twenty_percent() {
        let base = Duration::from_secs(100);
        assert_eq!(jittered(base, 0.0), Duration::from_secs(80));
        assert_eq!(jittered(base, 1.0), Duration::from_secs(120));
        assert_eq!(jittered(base, 7.0), Duration::from_secs(120));
    }

    #[test]
    fn digest_limits_detail_lines_but_logs_new_kinds() {
        let mut d = FailureDigest::default();
        let logged = (0..20)
            .filter(|i| d.record(&format!("f{i}"), "nats", "timed out"))
            .count();
        assert_eq!(logged, MAX_DETAIL_LINES);
        assert!(d.record("g", "io", "denied"), "first line of a new kind");
        assert!(!d.record("h", "io", "denied"));
        let s = d.flush().unwrap();
        assert_eq!(s.failed, 22);
        assert_eq!(s.suppressed, 22 - 6);
        assert_eq!(s.top_kind, "nats");
        assert_eq!(s.top_cause, "timed out");
        assert_eq!(s.example, "f0");
        assert!(d.flush().is_none());
        assert!(d.record("x", "nats", "timed out"), "window was reset");
    }

    #[test]
    fn tracker_logs_once_per_key_and_resolves() {
        let t0 = Instant::now();
        let mut t = PermissionTracker::default();
        assert!(t.record("a", "a", "op|/d|1", "ex", t0));
        assert!(!t.record("b", "b", "op|/d|1", "ex", t0));
        assert!(t.record("c", "c", "op|/e|1", "ex", t0), "other folder");
        assert!(!t.record("a", "a", "op|/d|1", "ex", t0 + Duration::from_secs(60)));
        assert!(t.record("a", "a", "op|/d|1", "ex", t0 + PERMISSION_RELOG));
        assert_eq!((t.items(), t.folders()), (3, 2));
        let r = t.resolve("a").unwrap();
        assert_eq!(r.remaining, vec!["b".to_owned()]);
        assert!(t.resolve("a").is_none());
        let r = t.resolve("b").unwrap();
        assert!(r.remaining.is_empty());
        t.drop_item("c");
        assert_eq!((t.items(), t.folders()), (0, 0));
    }

    #[test]
    fn tracker_moves_item_to_new_key_without_relog() {
        let t0 = Instant::now();
        let mut t = PermissionTracker::default();
        assert!(t.record("s:x", "s:x", "op|/d|1", "ex", t0));
        assert!(!t.record("s:x", "v:1", "op|/d|1", "ex", t0));
        assert_eq!(t.items(), 1);
    }

    #[test]
    fn retry_queue_reschedule_makes_entry_due() {
        let base = Instant::now();
        let file = |n: &str| {
            Item::Source(StableFile {
                path: format!("/data/inbox/{n}").into(),
                inbox_relpath: n.into(),
            })
        };
        let mut q = RetryQueue::default();
        q.insert(file("a"), 3, base + Duration::from_secs(600));
        q.insert(file("b"), 1, base + Duration::from_secs(10));
        assert!(q.reschedule(&file("a").key(), base));
        assert!(!q.reschedule("s:none", base));
        let a = q.pop_first().unwrap();
        assert_eq!((a.item, a.attempts), (file("a"), 3));
    }

    #[test]
    fn retry_queue_replaces_entries_and_orders_by_due() {
        let base = Instant::now();
        let file = |n: &str| {
            Item::Source(StableFile {
                path: format!("/data/inbox/{n}").into(),
                inbox_relpath: n.into(),
            })
        };
        let mut q = RetryQueue::default();
        q.insert(file("a"), 1, base + Duration::from_secs(30));
        q.insert(file("b"), 1, base + Duration::from_secs(10));
        q.insert(file("a"), 2, base + Duration::from_secs(20));
        assert_eq!(q.len(), 2);
        assert!(q.contains(&file("a")));
        assert_eq!(q.next_due(), Some(base + Duration::from_secs(10)));
        assert_eq!(q.pop_first().unwrap().item, file("b"));
        let a = q.pop_first().unwrap();
        assert_eq!((a.item, a.attempts), (file("a"), 2));
        assert!(q.is_empty() && q.pop_first().is_none());
    }
}
