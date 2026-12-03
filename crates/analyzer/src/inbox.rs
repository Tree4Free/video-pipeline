//! Inbox-Übernahmeschleife: nimmt stabile Dateien vom Watcher, übernimmt sie und wiederholt
//! fehlgeschlagene Versuche mit Backoff (statt sie bis zum Neustart liegen zu lassen).
//!
//! Die Schleife kennt kein NATS und ist über [`Emit`] und [`ProbeRunner`] testbar.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use vp_common::pause::PauseGate;
use vp_common::probe::ProbeRunner;

use crate::ingest::{Begun, Emit, IngestError, IngestInput, IngestOutcome, Ingestor};
use crate::watcher::StableFile;

/// Heartbeat-Grund: Proben warten auf ffprobe.
pub const REASON_PROBE_DEFER: &str = "probe_defer";
/// Heartbeat-Grund: Quelle liegt auf einem anderen Dateisystem als `work/`.
pub const REASON_CROSS_DEVICE: &str = "cross_device";
/// Heartbeat-Grund: Inbox-Dateien warten auf einen erneuten Versuch.
pub const REASON_INBOX_RETRY: &str = "inbox_retry";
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
    fn label(&self) -> String {
        match self {
            Item::Source(f) => f.inbox_relpath.clone(),
            Item::Video(id) => id.clone(),
        }
    }
}

struct Retry {
    item: Item,
    attempts: usize,
    due: Instant,
}

/// Einstellungen und Rückrufe der Schleife.
pub struct InboxLoop<F, G> {
    /// Wartezeiten zwischen Versuchen; danach bleibt es bei der letzten.
    pub backoff: Vec<Duration>,
    pub reasons: Arc<DegradedReasons>,
    pub shutdown: CancellationToken,
    /// Ergebnis eines abgeschlossenen Versuchs (z. B. `Deferred` behandeln).
    pub on_outcome: F,
    /// Jeder gescheiterte Versuch (Name, Fehler).
    pub on_error: G,
}

/// Übernimmt Dateien aus `rx`, bis Shutdown ist. Fehlgeschlagene Versuche werden wiederholt.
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
    let mut queue: Vec<Retry> = Vec::new();
    let mut closed = false;
    loop {
        if gate.is_paused() {
            tracing::info!("analyzer paused, inbox file waits");
            tokio::select! {
                () = gate.wait_until_running() => {}
                () = cfg.shutdown.cancelled() => return,
            }
        }
        let next_due = queue.iter().map(|r| r.due).min();
        tokio::select! {
            file = rx.recv(), if !closed => match file {
                Some(file) => {
                    if let Err(next) = attempt(Item::Source(file), &ingestor, &cfg).await {
                        schedule(&mut queue, next, 0, &cfg);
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
                match next_due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending().await,
                }
            } => {
                if gate.is_paused() {
                    continue;
                }
                let now = Instant::now();
                let (due, rest): (Vec<_>, Vec<_>) = queue.drain(..).partition(|r| r.due <= now);
                queue = rest;
                for retry in due {
                    if let Err(next) = attempt(retry.item, &ingestor, &cfg).await {
                        schedule(&mut queue, next, retry.attempts, &cfg);
                    }
                }
                report(&queue, &cfg);
            }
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
) -> Result<(), Item>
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
    match result {
        Ok(outcome) => {
            (cfg.on_outcome)(outcome);
            Ok(())
        }
        Err(e) => {
            (cfg.on_error)(&label, &e);
            Err(next)
        }
    }
}

/// Reiht einen gescheiterten Versuch mit Backoff ein; je Datei bzw. Video nur ein Eintrag.
fn schedule<F, G>(queue: &mut Vec<Retry>, item: Item, prior: usize, cfg: &InboxLoop<F, G>) {
    queue.retain(|r| r.item != item);
    let attempts = prior + 1;
    let wait = cfg
        .backoff
        .get((attempts - 1).min(cfg.backoff.len().saturating_sub(1)))
        .copied()
        .unwrap_or(Duration::from_secs(30));
    tracing::error!(
        inbox_relpath = %item.label(),
        attempt = attempts,
        retry_in_s = wait.as_secs_f64(),
        "inbox ingest failed, will retry"
    );
    queue.push(Retry {
        item,
        attempts,
        due: Instant::now() + wait,
    });
    report(queue, cfg);
}

fn report<F, G>(queue: &[Retry], cfg: &InboxLoop<F, G>) {
    cfg.reasons.set(
        REASON_INBOX_RETRY,
        (!queue.is_empty()).then(|| {
            format!(
                "{} Inbox-Datei(en) warten auf erneuten Versuch",
                queue.len()
            )
        }),
    );
}
