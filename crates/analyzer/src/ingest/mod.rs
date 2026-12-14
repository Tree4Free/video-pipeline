//! Ingest-Ablauf (Design-Doc 5.1–5.3, 10): Übernahme, SHA-256, Probe, Rejects, Hash-Auftrag.
//!
//! Jeder Schritt ist absturzsicher: Fortschritt steht im Marker ([`marker`]), Events werden
//! mit vorab gespeichertem Umschlag gesendet und nach einem Neustart mit gleicher Event-ID
//! wiederholt. Die Kernlogik hängt nur an [`Emit`] und [`ProbeRunner`] und ist ohne NATS testbar.

pub mod marker;
pub mod perm;

use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::json;
use sha2::{Digest, Sha256};
use vp_common::generated::{
    Envelope, FileAvailableV1, HashRequestedV1, JobStage, Origin, RejectReason, ServiceName, Ulid,
    VideoId, VideoIngestedV1, VideoProbedV1, VideoRejectedV1,
};
use vp_common::message::Message;
use vp_common::nats::{EventContext, NatsError, Publisher, Source, build_envelope};
use vp_common::paths::{PathError, StorageRoot, nfc, validate_logical};
use vp_common::probe::{ProbeInfo, ProbeRunner, Prober};

use crate::rejects::{RejectRules, Verdict, check_extension, evaluate_probe, file_extension};
use marker::MARKER_FILE;
pub use marker::{EventKind, IngestMarker, Pending, RejectInfo, Stage};
pub use perm::{FsOp, PermissionDenied};

use crate::watcher::StableFile;

/// Sendet einen fertigen Umschlag (immer mit der bereits vergebenen Event-ID).
pub trait Emit: Send + Sync {
    fn emit<M: Message>(
        &self,
        envelope: &Envelope,
    ) -> impl Future<Output = Result<(), NatsError>> + Send;

    /// Wie [`Emit::emit`] mit Subject-Suffix, z. B. `encode.requested.<profil>`.
    fn emit_to<M: Message>(
        &self,
        suffix: &str,
        envelope: &Envelope,
    ) -> impl Future<Output = Result<(), NatsError>> + Send;
}

impl<T: Emit> Emit for Arc<T> {
    fn emit<M: Message>(
        &self,
        envelope: &Envelope,
    ) -> impl Future<Output = Result<(), NatsError>> + Send {
        (**self).emit::<M>(envelope)
    }

    fn emit_to<M: Message>(
        &self,
        suffix: &str,
        envelope: &Envelope,
    ) -> impl Future<Output = Result<(), NatsError>> + Send {
        (**self).emit_to::<M>(suffix, envelope)
    }
}

/// Produktiv: über JetStream (`Publisher::republish`, gleiche Event-ID = Dedupe).
pub struct NatsEmit(pub Publisher);

impl Emit for NatsEmit {
    async fn emit<M: Message>(&self, envelope: &Envelope) -> Result<(), NatsError> {
        self.0.republish::<M>(envelope).await
    }

    async fn emit_to<M: Message>(
        &self,
        suffix: &str,
        envelope: &Envelope,
    ) -> Result<(), NatsError> {
        self.0.republish_to::<M>(suffix, envelope).await
    }
}

/// Test-Attrappe: sammelt `(subject, Umschlag)`; kann zum Scheitern gebracht werden.
#[derive(Default)]
pub struct MemoryEmit {
    sent: Mutex<Vec<(String, Envelope)>>,
    fail: Mutex<usize>,
}

impl MemoryEmit {
    pub fn new() -> Self {
        Self::default()
    }

    /// Die nächsten `n` Sendeversuche scheitern (simuliert Absturz/Ausfall nach dem Speichern).
    pub fn fail_next(&self, n: usize) {
        *self.fail.lock().unwrap() = n;
    }

    pub fn sent(&self) -> Vec<(String, Envelope)> {
        self.sent.lock().unwrap().clone()
    }
}

impl MemoryEmit {
    fn record(&self, subject: String, envelope: &Envelope) -> Result<(), NatsError> {
        let mut fail = self.fail.lock().unwrap();
        if *fail > 0 {
            *fail -= 1;
            return Err(NatsError::Publish("simulierter Ausfall".into()));
        }
        drop(fail);
        self.sent.lock().unwrap().push((subject, envelope.clone()));
        Ok(())
    }
}

impl Emit for MemoryEmit {
    async fn emit<M: Message>(&self, envelope: &Envelope) -> Result<(), NatsError> {
        self.record(M::SUBJECT.to_owned(), envelope)
    }

    async fn emit_to<M: Message>(
        &self,
        suffix: &str,
        envelope: &Envelope,
    ) -> Result<(), NatsError> {
        self.record(format!("{}.{suffix}", M::SUBJECT), envelope)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error("E/A-Fehler bei {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "{from} und {to} liegen auf verschiedenen Dateisystemen; die Pipeline kopiert und löscht nie"
    )]
    CrossDevice { from: PathBuf, to: PathBuf },
    /// `EPERM`/`EACCES` with diagnosis (#418); retried with its own, slower policy.
    #[error("{0}")]
    Permission(Box<PermissionDenied>),
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    Nats(#[from] NatsError),
    #[error("ungültige Daten: {0}")]
    Invalid(String),
}

impl IngestError {
    /// Short stable class name for logs and heartbeat texts.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Io { .. } => "io",
            Self::CrossDevice { .. } => "cross_device",
            Self::Permission(_) => "permission",
            Self::Path(_) => "path",
            Self::Nats(_) => "nats",
            Self::Invalid(_) => "invalid",
        }
    }

    /// Retrying cannot help: bad name or data, or a message that can never be published.
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::Path(_) | Self::Invalid(_) => true,
            Self::Nats(e) => matches!(e, NatsError::TooLarge { .. } | NatsError::Serialize(_)),
            Self::Io { .. } | Self::CrossDevice { .. } | Self::Permission(_) => false,
        }
    }

    /// The permission diagnosis, if this is a permission error.
    pub fn permission(&self) -> Option<&PermissionDenied> {
        match self {
            Self::Permission(p) => Some(p),
            _ => None,
        }
    }

    /// The error is a NATS outage (not a property of the single file).
    pub fn is_nats_outage(&self) -> bool {
        matches!(
            self,
            Self::Nats(NatsError::Connect(_) | NatsError::JetStream(_) | NatsError::Publish(_))
        )
    }
}

/// `Display` of the error followed by its `source()` chain, `": "`-separated; a source whose
/// text is already contained (like `Io`, which embeds its `source`) is skipped.
pub fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(src) = cur {
        let text = src.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        cur = src.source();
    }
    out
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> IngestError + '_ {
    move |source| IngestError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Filesystem operations of the ingest that can be replaced in tests to inject errors.
pub trait FsOps: Send + Sync {
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> std::io::Result<()>;
}

/// Production implementation: plain `std::fs`.
pub struct StdFs;

impl FsOps for StdFs {
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }

    fn create_dir_all(&self, path: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(path)
    }
}

/// Maps a failed filesystem call to the matching error class: cross-device, permission
/// (with diagnosis) or plain I/O.
pub fn fs_error(op: FsOp, path: &Path, to: Option<&Path>, e: std::io::Error) -> IngestError {
    if e.kind() == std::io::ErrorKind::CrossesDevices
        && let Some(to) = to
    {
        return IngestError::CrossDevice {
            from: path.to_owned(),
            to: to.to_owned(),
        };
    }
    if perm::is_permission_error(&e) {
        return IngestError::Permission(Box::new(perm::diagnose(
            op,
            path,
            to,
            e,
            perm::ProcessIds::current(),
            perm::FsFacts::of,
        )));
    }
    IngestError::Io {
        path: path.to_owned(),
        source: e,
    }
}

/// Eingang eines Ingests.
pub enum IngestInput {
    /// Stabile Datei aus dem Watcher (Quelle `manual`).
    Inbox(StableFile),
    /// `vp.file.available` (z. B. Download-Service).
    Available {
        envelope: Box<Envelope>,
        payload: FileAvailableV1,
    },
}

/// Ergebnis von [`Ingestor::begin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begun {
    /// Marker gespeichert; weiter mit [`Ingestor::resume_one`].
    Started { video_id: String },
    /// Quelle fehlt: nichts zu tun.
    Ignored,
}

/// Ergebnis eines Ingests.
#[derive(Debug, Clone, PartialEq)]
pub enum IngestOutcome {
    /// `hash.requested` gesendet; Datei liegt unter `work/<id>/`.
    Done { video_id: String },
    /// Abgewiesen; Datei liegt unter `rejected/<id>/`.
    Rejected { video_id: String, reason: String },
    /// Probe nicht möglich (z. B. ffprobe fehlt); später mit [`Ingestor::resume_one`] wiederholen.
    Deferred { video_id: String, detail: String },
    /// Quelle fehlt bzw. ist schon übernommen: nichts zu tun.
    Ignored,
}

/// Result of [`Ingestor::retry_reject`].
#[derive(Debug, Clone, PartialEq)]
pub enum RetryRejectOutcome {
    /// No probe/hash reject of this video to retry (no marker, other stage or reason).
    NotApplicable { video_id: String },
    /// The ingest continued from the rejected stage; carries its result.
    Retried(IngestOutcome),
}

/// Result of [`Ingestor::on_hash_rejected`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashRejectOutcome {
    /// The file now lies under `rejected/<id>/`; the marker says `Rejected` (`HASH_FAILED`).
    Moved { video_id: String },
    /// This event was handled before.
    AlreadyHandled { video_id: String },
    /// No marker, or the video is not waiting for its hash; nothing moved.
    Ignored { video_id: String },
}

/// Der Ingest-Ablauf.
pub struct Ingestor<E: Emit, P: ProbeRunner> {
    root: StorageRoot,
    emit: E,
    prober: Prober<P>,
    source: Source,
    rules: RwLock<RejectRules>,
    /// Ein Ingest nach dem anderen (NAS-I/O, kein Wettlauf Watcher ↔ Consumer).
    serial: tokio::sync::Mutex<()>,
    /// `source_fs_relpath` -> `video_id` of markers still in `Stage::Created` (lazily scanned
    /// once); lets a repeated report of the same inbox file reuse its marker (#412).
    created_by_source: Mutex<Option<HashMap<String, String>>>,
    fs: Arc<dyn FsOps>,
}

impl<E: Emit, P: ProbeRunner> Ingestor<E, P> {
    pub fn new(
        root: StorageRoot,
        emit: E,
        prober: Prober<P>,
        source: Source,
        rules: RejectRules,
    ) -> Self {
        Self {
            root,
            emit,
            prober,
            source,
            rules: RwLock::new(rules),
            serial: tokio::sync::Mutex::new(()),
            created_by_source: Mutex::new(None),
            fs: Arc::new(StdFs),
        }
    }

    /// Replaces the filesystem operations (error injection in tests).
    pub fn with_fs(mut self, fs: Arc<dyn FsOps>) -> Self {
        self.fs = fs;
        self
    }

    fn created_index<R>(&self, f: impl FnOnce(&mut HashMap<String, String>) -> R) -> R {
        let mut guard = self.created_by_source.lock().unwrap();
        f(guard.get_or_insert_with(|| self.scan_created()))
    }

    fn scan_created(&self) -> HashMap<String, String> {
        let Ok(entries) = std::fs::read_dir(self.root.root().join("work")) else {
            return HashMap::new();
        };
        entries
            .flatten()
            .filter_map(|e| IngestMarker::load(&e.path()).ok())
            .filter(|m| m.stage == Stage::Created && m.pending.is_none())
            .filter_map(|m| m.source_fs_relpath.map(|rel| (rel, m.video_id)))
            .collect()
    }

    /// Neue Regeln gelten für alle folgenden Prüfungen.
    pub fn set_rules(&self, rules: RejectRules) {
        *self.rules.write().unwrap() = rules;
    }

    fn rules(&self) -> RejectRules {
        self.rules.read().unwrap().clone()
    }

    fn work_dir(&self, id: &str) -> PathBuf {
        self.root.root().join("work").join(id)
    }

    /// Übernimmt eine Datei und führt den Ingest bis zum Abschluss (oder Defer) durch.
    pub async fn ingest(&self, input: IngestInput) -> Result<IngestOutcome, IngestError> {
        let _serial = self.serial.lock().await;
        match self.prepare(input)? {
            Some(marker) => self.drive(marker).await,
            None => Ok(IngestOutcome::Ignored),
        }
    }

    /// Legt den Marker an (bzw. findet ihn) und speichert ihn, ohne die Datei zu verschieben.
    /// Danach setzt [`Ingestor::resume_one`] den Ingest fort; scheitert das, bleibt der Marker
    /// bestehen und der Aufrufer kann es wiederholen.
    pub async fn begin(&self, input: IngestInput) -> Result<Begun, IngestError> {
        let _serial = self.serial.lock().await;
        Ok(match self.prepare(input)? {
            Some(marker) => Begun::Started {
                video_id: marker.video_id,
            },
            None => Begun::Ignored,
        })
    }

    /// `None`, wenn die Quelle fehlt (nichts zu tun).
    fn prepare(&self, input: IngestInput) -> Result<Option<IngestMarker>, IngestError> {
        let marker = match input {
            IngestInput::Inbox(file) => {
                let (logical, fs_relpath) = self.inbox_paths(&file.path)?;
                if !file.path.exists() {
                    return Ok(None);
                }
                // Same file reported again while its marker never left `Created`: reuse it.
                let known = self.created_index(|idx| idx.get(&fs_relpath).cloned());
                if let Some(id) = known {
                    match IngestMarker::load(&self.work_dir(&id)) {
                        Ok(m) if m.stage == Stage::Created && m.pending.is_none() => {
                            return Ok(Some(m));
                        }
                        _ => self.created_index(|idx| {
                            idx.remove(&fs_relpath);
                        }),
                    }
                }
                let mut marker = self.new_marker(
                    logical,
                    Origin::Manual,
                    None,
                    Some(nfc(&file.inbox_relpath)),
                    None,
                );
                marker.source_fs_relpath = Some(fs_relpath);
                marker
            }
            IngestInput::Available { envelope, payload } => {
                if let Some(existing) = self.find_by_source_event(envelope.id.as_str()) {
                    return Ok(Some(existing));
                }
                let phys = self.root.to_physical(payload.path.as_str())?;
                if !phys.exists() {
                    return Ok(None);
                }
                self.new_marker(
                    payload.path.to_string(),
                    payload.origin,
                    payload.origin_ref.map(|r| r.to_string()),
                    None,
                    Some(envelope.id.to_string()),
                )
            }
        };
        let dir = self.work_dir(&marker.video_id);
        self.fs
            .create_dir_all(&dir)
            .map_err(|e| fs_error(FsOp::CreateWorkDir, &dir, None, e))?;
        if let Err(e) = marker.save(&dir) {
            // Do not leave an empty `work/<id>/` behind (non-recursive, so never deletes data).
            let _ = std::fs::remove_dir(&dir);
            return Err(fs_error(FsOp::WriteMarker, &dir, None, e));
        }
        if let Some(rel) = marker.source_fs_relpath.clone() {
            self.created_index(|idx| {
                idx.insert(rel, marker.video_id.clone());
            });
        }
        Ok(Some(marker))
    }

    /// Pfad einer Inbox-Datei unter der Wurzel: (logischer Pfad in NFC, Pfad auf der Platte).
    /// Dateisysteme wie SMB von macOS liefern zerlegte Namen (NFD); der logische Pfad wird
    /// normalisiert, der Platten-Pfad bleibt für das `rename` erhalten.
    fn inbox_paths(&self, physical: &Path) -> Result<(String, String), PathError> {
        let rest = physical
            .strip_prefix(self.root.root())
            .map_err(|_| PathError::OutsideRoot(physical.to_owned()))?;
        let mut segs = Vec::new();
        for c in rest.components() {
            match c {
                Component::Normal(s) => segs.push(s.to_str().ok_or_else(|| {
                    PathError::InvalidComponent(s.to_string_lossy().into_owned())
                })?),
                Component::ParentDir => return Err(PathError::ParentDir),
                _ => return Err(PathError::OutsideRoot(physical.to_owned())),
            }
        }
        let raw = segs.join("/");
        let logical = segs.iter().map(|s| nfc(s)).collect::<Vec<_>>().join("/");
        validate_logical(&logical)?;
        Ok((logical, raw))
    }

    /// Physischer Pfad der Quelle: bevorzugt die Schreibweise auf der Platte.
    fn source_physical(&self, m: &IngestMarker) -> Result<PathBuf, IngestError> {
        match &m.source_fs_relpath {
            Some(rel) => {
                check_structure(rel)?;
                Ok(rel
                    .split('/')
                    .fold(self.root.root().to_path_buf(), |p, seg| p.join(seg)))
            }
            None => Ok(self.root.to_physical(&m.source_path)?),
        }
    }

    fn new_marker(
        &self,
        source_path: String,
        origin: Origin,
        origin_ref: Option<String>,
        inbox_relpath: Option<String>,
        source_event_id: Option<String>,
    ) -> IngestMarker {
        let original_name = source_path
            .rsplit('/')
            .next()
            .unwrap_or(&source_path)
            .to_owned();
        IngestMarker {
            video_id: ulid::Ulid::generate().to_string(),
            original_ext: file_extension(Path::new(&original_name)).unwrap_or_default(),
            original_name,
            inbox_relpath,
            origin,
            origin_ref,
            source_event_id,
            source_path,
            source_fs_relpath: None,
            stage: Stage::Created,
            pending: None,
            reject: None,
            sha256: None,
            probe: None,
            decision: None,
            resolution: None,
            encode_decision: None,
            retries: Vec::new(),
            encode_excluded: None,
            last_scheduled_event_id: None,
            selections: Vec::new(),
            retry_rejections: Vec::new(),
            resolve_rejection: None,
            restore_to: None,
            handled: Vec::new(),
            size_bytes: None,
            duration_s: None,
            last_event_id: None,
        }
    }

    fn find_by_source_event(&self, event_id: &str) -> Option<IngestMarker> {
        let entries = std::fs::read_dir(self.root.root().join("work")).ok()?;
        entries.flatten().find_map(|e| {
            IngestMarker::load(&e.path())
                .ok()
                .filter(|m| m.source_event_id.as_deref() == Some(event_id))
        })
    }

    /// Setzt alle unfertigen Ingests fort (beim Start vor Watcher und Consumer).
    /// Fehler einzelner Videos (z. B. EXDEV, kaputter Marker) werden geloggt und übersprungen,
    /// ein NATS-Ausfall bricht ab.
    pub async fn resume_all(&self) -> Result<Vec<IngestOutcome>, IngestError> {
        let _serial = self.serial.lock().await;
        let work = self.root.root().join("work");
        let mut out = Vec::new();
        let entries = match std::fs::read_dir(&work) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(io_err(&work)(e)),
        };
        let mut markers: Vec<IngestMarker> = entries
            .flatten()
            .filter(|e| e.path().join(MARKER_FILE).exists())
            .filter_map(|e| match IngestMarker::load(&e.path()) {
                Ok(m) => Some(m),
                Err(err) => {
                    tracing::error!(dir = %e.path().display(), error = %err, "Marker nicht lesbar");
                    None
                }
            })
            .filter(|m| !m.stage.is_final())
            .collect();
        markers.sort_by(|a, b| a.video_id.cmp(&b.video_id));
        for m in markers {
            tracing::info!(video_id = %m.video_id, stage = ?m.stage, "Ingest wird fortgesetzt");
            let video_id = m.video_id.clone();
            match self.drive(m).await {
                Ok(outcome) => out.push(outcome),
                // NATS-Ausfall: Start abbrechen; alles andere betrifft nur dieses Video.
                Err(e @ IngestError::Nats(_)) => return Err(e),
                Err(e) => {
                    tracing::error!(%video_id, error = %e, "Wiederanlauf dieses Videos fehlgeschlagen, wird übersprungen");
                }
            }
        }
        Ok(out)
    }

    /// Setzt einen einzelnen Ingest fort (z. B. nach `Deferred`).
    pub async fn resume_one(&self, video_id: &str) -> Result<IngestOutcome, IngestError> {
        let _serial = self.serial.lock().await;
        let marker = IngestMarker::load(&self.work_dir(video_id))
            .map_err(io_err(&self.work_dir(video_id)))?;
        self.drive(marker).await
    }

    /// Handles `vp.job.retry` with `stage: ingest`/`probe` (analyzer reject) or `stage: hash`
    /// (hash-worker reject, #427): moves the file from `rejected/<id>/` back to `work/<id>/` and
    /// continues the ingest with the current rules: a probe retry probes again (`video.probed`
    /// and `hash.requested`, or a new `video.rejected`), a hash retry queues `hash.requested`
    /// again. A redelivered command only continues an unfinished retry.
    pub async fn retry_reject(
        &self,
        command_id: &str,
        video_id: &str,
        stage: JobStage,
    ) -> Result<RetryRejectOutcome, IngestError> {
        let not_applicable = || {
            Ok(RetryRejectOutcome::NotApplicable {
                video_id: video_id.to_owned(),
            })
        };
        let hash = match stage {
            JobStage::Ingest | JobStage::Probe => false,
            JobStage::Hash => true,
            _ => return not_applicable(),
        };
        let _serial = self.serial.lock().await;
        let dir = self.work_dir(video_id);
        let mut m = match IngestMarker::load(&dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return not_applicable(),
            Err(e) => return Err(io_err(&dir)(e)),
        };
        if m.handled.iter().any(|h| h == command_id) {
            return Ok(RetryRejectOutcome::Retried(self.drive(m).await?));
        }
        let reason = m.reject.as_ref().map(|r| r.reason);
        let rejected = m.stage == Stage::Rejected && m.pending.is_none();
        let applicable = rejected
            && if hash {
                reason == Some(RejectReason::HashFailed)
            } else {
                matches!(
                    reason,
                    Some(
                        RejectReason::UnsupportedExtension
                            | RejectReason::ProbeFailed
                            | RejectReason::NoVideoStream
                            | RejectReason::TooShort
                    )
                )
            };
        if !applicable {
            tracing::info!(%video_id, stage = ?m.stage, ?reason, ?stage, "job.retry: no matching reject, ignored");
            return not_applicable();
        }
        let target = if hash {
            Stage::Probed
        } else if m.sha256.is_some() {
            Stage::Ingested
        } else {
            Stage::Moved
        };
        m.handled.push(command_id.to_owned());
        m.restore_to = Some(target);
        m.stage = Stage::Restoring;
        // The retried events are caused by the command.
        m.last_event_id = Some(command_id.to_owned());
        m.save(&dir).map_err(io_err(&dir))?;
        tracing::info!(%video_id, ?stage, "job.retry: reject is retried");
        Ok(RetryRejectOutcome::Retried(self.drive(m).await?))
    }

    /// Handles `vp.video.rejected` from the hash worker (#428): the hash worker mounts `/data`
    /// read-only, so the analyzer, which owns `work/<id>/`, moves the file to `rejected/<id>/`
    /// (the path the reject already names) and records the reject in the marker, so that a
    /// later `job.retry` (`stage: hash`) finds it. Sends nothing.
    pub async fn on_hash_rejected(
        &self,
        event_id: &str,
        video_id: &str,
        detail: &str,
    ) -> Result<HashRejectOutcome, IngestError> {
        let _serial = self.serial.lock().await;
        let dir = self.work_dir(video_id);
        let video_id = video_id.to_owned();
        let mut m = match IngestMarker::load(&dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(HashRejectOutcome::Ignored { video_id });
            }
            Err(e) => return Err(io_err(&dir)(e)),
        };
        if m.handled.iter().any(|h| h == event_id) {
            return Ok(HashRejectOutcome::AlreadyHandled { video_id });
        }
        if m.stage != Stage::Done || m.pending.is_some() {
            tracing::warn!(%video_id, stage = ?m.stage, "hash reject for a video not waiting for its hash; nothing moved");
            return Ok(HashRejectOutcome::Ignored { video_id });
        }
        self.move_to_rejected(&m)?;
        m.reject = Some(RejectInfo {
            reason: RejectReason::HashFailed,
            detail: detail.to_owned(),
        });
        m.stage = Stage::Rejected;
        m.handled.push(event_id.to_owned());
        m.last_event_id = Some(event_id.to_owned());
        m.save(&dir).map_err(io_err(&dir))?;
        Ok(HashRejectOutcome::Moved { video_id })
    }

    async fn drive(&self, mut m: IngestMarker) -> Result<IngestOutcome, IngestError> {
        let dir = self.work_dir(&m.video_id);
        loop {
            if let Some(p) = m.pending.clone() {
                self.send(&p).await?;
                m.stage = p.next_stage;
                m.pending = None;
                m.save(&dir).map_err(io_err(&dir))?;
                continue;
            }
            match m.stage {
                Stage::Created => {
                    if !self.move_to_work(&mut m)? {
                        m.stage = Stage::Rejected;
                        tracing::error!(video_id = %m.video_id, "Quelle und Arbeitsdatei fehlen; Ingest verworfen");
                    } else {
                        m.stage = Stage::Moved;
                    }
                    m.save(&dir).map_err(io_err(&dir))?;
                    if let Some(rel) = &m.source_fs_relpath {
                        self.created_index(|idx| {
                            if idx.get(rel) == Some(&m.video_id) {
                                idx.remove(rel);
                            }
                        });
                    }
                }
                Stage::Moved => self.after_move(&mut m).await?,
                Stage::Ingested => {
                    if let Some(outcome) = self.probe_step(&mut m).await? {
                        return Ok(outcome);
                    }
                }
                Stage::Probed => {
                    let payload: HashRequestedV1 = payload(json!({
                        "video_id": m.video_id,
                        "path": self.work_logical(&m),
                        "sha256": m.sha256,
                        "duration_s": m.duration_s,
                    }))?;
                    let ctx = self.context(&m, m.last_event_id.clone())?;
                    self.queue(
                        &mut m,
                        EventKind::HashRequested,
                        &payload,
                        &ctx,
                        Stage::Done,
                    )?;
                }
                Stage::Rejecting => self.reject_step(&mut m)?,
                Stage::Restoring => self.restore_step(&mut m)?,
                Stage::Done
                | Stage::Deciding
                | Stage::EncodeRequested
                | Stage::SortRequested
                | Stage::DuplicateMoving
                | Stage::DuplicateDetected
                | Stage::Resolving
                | Stage::Resolved => {
                    return Ok(IngestOutcome::Done {
                        video_id: m.video_id,
                    });
                }
                Stage::Rejected => {
                    return Ok(match &m.reject {
                        Some(r) => IngestOutcome::Rejected {
                            video_id: m.video_id.clone(),
                            reason: r.reason.to_string(),
                        },
                        None => IngestOutcome::Ignored,
                    });
                }
            }
        }
    }

    fn file_name(m: &IngestMarker) -> String {
        m.file_name()
    }

    fn work_logical(&self, m: &IngestMarker) -> String {
        format!("work/{}/{}", m.video_id, Self::file_name(m))
    }

    fn rejected_logical(&self, m: &IngestMarker) -> String {
        format!("rejected/{}/{}", m.video_id, Self::file_name(m))
    }

    /// `rename` ohne Kopieren: verschiedene Dateisysteme sind ein Fehler.
    fn rename(&self, op: FsOp, from: &Path, to: &Path) -> Result<(), IngestError> {
        self.fs
            .rename(from, to)
            .map_err(|e| fs_error(op, from, Some(to), e))
    }

    /// `true`, wenn die Datei jetzt in `work/` liegt.
    fn move_to_work(&self, m: &mut IngestMarker) -> Result<bool, IngestError> {
        let src = self.source_physical(m)?;
        let dst = self.root.to_physical(&self.work_logical(m))?;
        if src.exists() {
            self.rename(FsOp::MoveToWork, &src, &dst)?;
            Ok(true)
        } else {
            Ok(dst.exists())
        }
    }

    async fn after_move(&self, m: &mut IngestMarker) -> Result<(), IngestError> {
        let dir = self.work_dir(&m.video_id);
        let rules = self.rules();
        if let Err(r) = check_extension(Path::new(&m.original_name), &rules) {
            m.reject = Some(RejectInfo {
                reason: r.reason,
                detail: r.detail,
            });
            m.stage = Stage::Rejecting;
            return m.save(&dir).map_err(io_err(&dir));
        }
        let file = self.root.to_physical(&self.work_logical(m))?;
        let (sha, size) = hash_file(file.clone()).await.map_err(io_err(&file))?;
        m.sha256 = Some(sha);
        m.size_bytes = Some(size);
        let payload: VideoIngestedV1 = payload(json!({
            "video_id": m.video_id,
            "original_name": m.original_name,
            "origin": m.origin,
            "origin_ref": m.origin_ref,
            "inbox_relpath": m.inbox_relpath,
            "path": self.work_logical(m),
            "size_bytes": size,
            "sha256": m.sha256,
        }))?;
        let ctx = self.context(m, m.source_event_id.clone())?;
        self.queue(m, EventKind::Ingested, &payload, &ctx, Stage::Ingested)
    }

    /// `Some(outcome)` nur bei Defer.
    async fn probe_step(&self, m: &mut IngestMarker) -> Result<Option<IngestOutcome>, IngestError> {
        let dir = self.work_dir(&m.video_id);
        let file = self.root.to_physical(&self.work_logical(m))?;
        let result = self.prober.probe(&file).await;
        match evaluate_probe(result, &self.rules()) {
            Verdict::Accept(info) => {
                m.duration_s = Some(info.duration_s);
                m.probe = Some(info.clone());
                let payload: VideoProbedV1 = payload(json!({
                    "video_id": m.video_id,
                    "probe": probe_json(&info)?,
                }))?;
                let ctx = self.context(m, m.last_event_id.clone())?;
                self.queue(m, EventKind::Probed, &payload, &ctx, Stage::Probed)?;
                Ok(None)
            }
            Verdict::Reject(r) => {
                m.reject = Some(RejectInfo {
                    reason: r.reason,
                    detail: r.detail,
                });
                m.stage = Stage::Rejecting;
                m.save(&dir).map_err(io_err(&dir))?;
                Ok(None)
            }
            Verdict::Defer { detail } => Ok(Some(IngestOutcome::Deferred {
                video_id: m.video_id.clone(),
                detail,
            })),
        }
    }

    /// Moves `work/<id>/<file>` to `rejected/<id>/<file>` if it is still in `work/`.
    fn move_to_rejected(&self, m: &IngestMarker) -> Result<(), IngestError> {
        let from = self.root.to_physical(&self.work_logical(m))?;
        let to = self.root.to_physical(&self.rejected_logical(m))?;
        if from.exists() {
            if let Some(parent) = to.parent() {
                self.fs
                    .create_dir_all(parent)
                    .map_err(|e| fs_error(FsOp::CreateWorkDir, parent, None, e))?;
            }
            self.rename(FsOp::MoveToRejected, &from, &to)?;
        }
        Ok(())
    }

    /// [`Stage::Restoring`]: moves the file back to `work/` and continues at `restore_to`. If
    /// the file is gone from both places, the retry ends in a new `video.rejected`.
    fn restore_step(&self, m: &mut IngestMarker) -> Result<(), IngestError> {
        let dir = self.work_dir(&m.video_id);
        let from = self.root.to_physical(&self.rejected_logical(m))?;
        let to = self.root.to_physical(&self.work_logical(m))?;
        let target = m.restore_to.take();
        if from.exists() {
            self.rename(FsOp::MoveToWork, &from, &to)?;
        } else if !to.exists() {
            let reason = m
                .reject
                .as_ref()
                .map_or(RejectReason::ProbeFailed, |r| r.reason);
            tracing::warn!(video_id = %m.video_id, "retry: file missing under rejected/ and work/");
            m.reject = Some(RejectInfo {
                reason,
                detail: "Wiederholung nicht möglich: Datei fehlt unter rejected/ und work/"
                    .to_owned(),
            });
            m.stage = Stage::Rejecting;
            return m.save(&dir).map_err(io_err(&dir));
        }
        m.reject = None;
        m.stage = target.unwrap_or(Stage::Ingested);
        m.save(&dir).map_err(io_err(&dir))
    }

    fn reject_step(&self, m: &mut IngestMarker) -> Result<(), IngestError> {
        let info = m
            .reject
            .clone()
            .ok_or_else(|| IngestError::Invalid("Rejecting ohne Grund".into()))?;
        self.move_to_rejected(m)?;
        let payload: VideoRejectedV1 = payload(json!({
            "video_id": m.video_id,
            "reason": info.reason,
            "detail": info.detail,
            "service": ServiceName::Analyzer,
            "original_name": m.original_name,
            "inbox_relpath": m.inbox_relpath,
            "path": self.rejected_logical(m),
        }))?;
        let cause = m
            .last_event_id
            .clone()
            .or_else(|| m.source_event_id.clone());
        let ctx = self.context(m, cause)?;
        self.queue(m, EventKind::Rejected, &payload, &ctx, Stage::Rejected)
    }

    fn context(
        &self,
        m: &IngestMarker,
        cause: Option<String>,
    ) -> Result<EventContext, IngestError> {
        let id = video_id(&m.video_id)?;
        let mut ctx = EventContext::for_video(&id);
        ctx.causation_id = cause
            .map(|c| Ulid::try_from(c.as_str()))
            .transpose()
            .map_err(|e| IngestError::Invalid(e.to_string()))?;
        Ok(ctx)
    }

    /// Baut den Umschlag und speichert ihn im Marker (noch nicht gesendet).
    fn queue<M: Message>(
        &self,
        m: &mut IngestMarker,
        kind: EventKind,
        payload: &M,
        ctx: &EventContext,
        next_stage: Stage,
    ) -> Result<(), IngestError> {
        let envelope = build_envelope(payload, &self.source, ctx)?;
        m.last_event_id = Some(envelope.id.to_string());
        m.pending = Some(Pending {
            kind,
            envelope,
            next_stage,
        });
        let dir = self.work_dir(&m.video_id);
        m.save(&dir).map_err(io_err(&dir))
    }

    async fn send(&self, p: &Pending) -> Result<(), IngestError> {
        let e = &p.envelope;
        match p.kind {
            EventKind::Ingested => self.emit.emit::<VideoIngestedV1>(e).await?,
            EventKind::Probed => self.emit.emit::<VideoProbedV1>(e).await?,
            EventKind::HashRequested => self.emit.emit::<HashRequestedV1>(e).await?,
            EventKind::Rejected => self.emit.emit::<VideoRejectedV1>(e).await?,
        }
        Ok(())
    }
}

/// Strukturprüfung wie [`validate_logical`], aber ohne NFC-Pflicht (Namen auf der Platte).
fn check_structure(rel: &str) -> Result<(), PathError> {
    if rel.is_empty() {
        return Err(PathError::Empty);
    }
    let bytes = rel.as_bytes();
    if rel.starts_with('/') || rel.starts_with('\\') || (bytes.len() >= 2 && bytes[1] == b':') {
        return Err(PathError::Absolute);
    }
    for seg in rel.split('/') {
        match seg {
            "" | "." => return Err(PathError::InvalidComponent(seg.to_owned())),
            ".." => return Err(PathError::ParentDir),
            _ if seg.contains(['\0', '\\']) => {
                return Err(PathError::InvalidComponent(seg.to_owned()));
            }
            _ => {}
        }
    }
    Ok(())
}

fn payload<M: Message>(value: serde_json::Value) -> Result<M, IngestError> {
    serde_json::from_value(value).map_err(|e| IngestError::Invalid(format!("{}: {e}", M::TYPE)))
}

fn video_id(id: &str) -> Result<VideoId, IngestError> {
    Ulid::try_from(id)
        .map(VideoId)
        .map_err(|e| IngestError::Invalid(e.to_string()))
}

fn probe_json(info: &ProbeInfo) -> Result<serde_json::Value, IngestError> {
    serde_json::to_value(info).map_err(|e| IngestError::Invalid(e.to_string()))
}

/// SHA-256 (hex) und Größe, streamend mit 1-MiB-Puffer, abseits des Async-Executors.
async fn hash_file(path: PathBuf) -> std::io::Result<(String, u64)> {
    tokio::task::spawn_blocking(move || {
        let mut f = std::fs::File::open(&path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut size = 0u64;
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            size += n as u64;
        }
        let hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok((hex, size))
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Für Aufrufer, die einen geteilten Ingestor halten.
pub type SharedIngestor<E, P> = Arc<Ingestor<E, P>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_chain_skips_sources_already_in_the_text() {
        let io = IngestError::Io {
            path: "/x".into(),
            source: std::io::Error::other("disk gone"),
        };
        assert_eq!(error_chain(&io), "E/A-Fehler bei /x: disk gone");

        #[derive(Debug, thiserror::Error)]
        #[error("outer")]
        struct Outer(#[source] std::io::Error);
        let nested = Outer(std::io::Error::other("inner cause"));
        assert_eq!(error_chain(&nested), "outer: inner cause");
    }

    #[test]
    fn error_classes() {
        let publish = IngestError::Nats(NatsError::Publish("timed out".into()));
        assert_eq!(publish.kind(), "nats");
        assert!(publish.is_nats_outage() && !publish.is_permanent());
        let big = IngestError::Nats(NatsError::TooLarge { size: 2, max: 1 });
        assert!(big.is_permanent() && !big.is_nats_outage());
        assert!(IngestError::Invalid("x".into()).is_permanent());
        let io = IngestError::Io {
            path: "/x".into(),
            source: std::io::Error::other("e"),
        };
        assert!(!io.is_permanent() && io.kind() == "io");
    }
}
