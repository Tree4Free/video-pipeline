//! Rekursiver Inbox-Watcher (Design-Doc 5.1).
//!
//! Überwacht die Inbox inklusive aller Unterordner per `notify` und sichert das mit einem
//! periodischen rekursiven Vollscan ab, weil Dateisystem-Events verloren gehen können.
//! Gemeldet wird eine Datei erst, wenn Größe und Änderungszeit über
//! [`WatcherConfig::stability_period`] unverändert geblieben sind, und jede Datei nur einmal.
//!
//! Das Modul kennt kein NATS: Es liefert nur „stabile Datei gefunden“ ([`StableFile`]).
//! Übernahme per `rename` und Events sind Sache des Ingest.
//!
//! Aufbau:
//! - [`InboxTracker`]: synchroner Kern ohne Threads, Zeit wird hineingereicht (testbar).
//! - [`spawn`]: startet `notify` und einen Arbeits-Thread, der den Kern antreibt, und gibt
//!   einen asynchronen Empfänger für [`StableFile`] zurück.

use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use notify::{EventKind, RecursiveMode, Watcher as _};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::protected::ProtectedDirs;

/// Einstellungen des Inbox-Watchers.
#[derive(Debug, Clone)]
pub struct WatcherConfig {
    /// Physischer Pfad der Inbox (z. B. `/data/inbox`).
    pub inbox: PathBuf,
    /// So lange müssen Größe und Änderungszeit unverändert sein, bevor eine Datei gemeldet wird.
    pub stability_period: Duration,
    /// Abstand der rekursiven Vollscans (Absicherung gegen verlorene FS-Events).
    pub full_scan_interval: Duration,
    /// Abstand, in dem Kandidaten auf Stabilität geprüft werden.
    pub poll_interval: Duration,
    /// So lange muss ein Unterordner leer sein (abgesehen von Systemdateien), bevor er
    /// entfernt wird.
    pub cleanup_delay: Duration,
    /// Subfolders the cleanup never removes (live-updatable handle).
    pub protected_dirs: ProtectedDirs,
}

impl WatcherConfig {
    /// Konfiguration mit Standardwerten für die angegebene Inbox.
    pub fn new(inbox: impl Into<PathBuf>) -> Self {
        Self {
            inbox: inbox.into(),
            stability_period: Duration::from_secs(30),
            full_scan_interval: Duration::from_secs(60),
            poll_interval: Duration::from_secs(1),
            cleanup_delay: Duration::from_secs(600),
            protected_dirs: ProtectedDirs::default(),
        }
    }
}

/// Eine Datei in der Inbox, deren Größe und Änderungszeit lange genug unverändert waren.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StableFile {
    /// Physischer Pfad der Datei.
    pub path: PathBuf,
    /// Pfad relativ zur Inbox mit `/` als Trenner, z. B. `Konzerte/2024/Lena - Lied.mp4`.
    pub inbox_relpath: String,
}

/// Warum eine Datei in der Inbox nicht übernommen wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    /// Versteckte Datei (`.name`).
    Hidden,
    /// Liegt in einem versteckten Ordner.
    HiddenFolder,
    /// Systemdatei (`._*`, `.DS_Store`, `Thumbs.db`, `desktop.ini`).
    SystemFile,
    /// Unfertige Kopie (`.part`, `.tmp`).
    PartialCopy,
    /// Name ist kein gültiges UTF-8.
    NonUtf8,
}

/// Ergebnis eines rekursiven Vollscans.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanStats {
    /// Verfolgte Dateien (Kandidaten und bereits gemeldete).
    pub files: usize,
    /// Davon in diesem Scan neu als Kandidat aufgenommen.
    pub new_candidates: usize,
    /// Ignorierte Dateien.
    pub ignored: usize,
    /// Nicht lesbare Verzeichnisse.
    pub unreadable_dirs: usize,
}

/// Fehler beim Start des Watchers.
#[derive(Debug, thiserror::Error)]
pub enum WatcherError {
    #[error("Inbox {path} ist kein Verzeichnis oder nicht lesbar: {source}")]
    Inbox {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Watcher-Thread konnte nicht gestartet werden: {0}")]
    Thread(#[source] io::Error),
}

pub use vp_common::paths::is_ignored_name;

/// Systemdateien, die beim Aufräumen eines leeren Unterordners mit entfernt werden dürfen.
///
/// Bewusst enger als [`is_ignored_name`]: Unfertige Kopien (`.part`/`.tmp`) und sonstige
/// versteckte Dateien könnten Nutzerdaten sein und verhindern das Aufräumen.
fn is_removable_system_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with("._") || name == ".DS_Store" || lower == "thumbs.db" || lower == "desktop.ini"
}

/// Größe, Änderungszeit und (unter Unix) Identität einer Datei.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    size: u64,
    mtime: Option<SystemTime>,
    identity: Option<(u64, u64)>,
}

impl Fingerprint {
    fn of(meta: &Metadata) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let identity = None;
        Self {
            size: meta.len(),
            mtime: meta.modified().ok(),
            identity,
        }
    }

    /// Dieselbe Datei (nicht zwingend unverändert)? Ohne Identität nur über den Pfad.
    fn same_file(&self, other: &Self) -> bool {
        match (self.identity, other.identity) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }
}

#[derive(Debug)]
struct Candidate {
    fingerprint: Fingerprint,
    unchanged_since: Instant,
}

/// Synchroner Kern des Watchers: merkt sich Kandidaten, bereits gemeldete Dateien und
/// leere Unterordner. Alle Zeitpunkte werden hineingereicht.
#[derive(Debug)]
pub struct InboxTracker {
    config: WatcherConfig,
    candidates: HashMap<PathBuf, Candidate>,
    reported: HashMap<PathBuf, Fingerprint>,
    empty_since: HashMap<PathBuf, Instant>,
    /// Pfade, für die Ignorieren bzw. ein Lesefehler schon geloggt wurde (je Pfad einmal).
    logged: HashSet<PathBuf>,
}

impl InboxTracker {
    pub fn new(config: WatcherConfig) -> Self {
        Self {
            config,
            candidates: HashMap::new(),
            reported: HashMap::new(),
            empty_since: HashMap::new(),
            logged: HashSet::new(),
        }
    }

    pub fn config(&self) -> &WatcherConfig {
        &self.config
    }

    /// Rekursiver Vollscan der Inbox. Nimmt neue Dateien als Kandidaten auf und vergisst
    /// Dateien, die nicht mehr da sind (z. B. weil der Ingest sie übernommen hat).
    pub fn full_scan(&mut self, now: Instant) -> ScanStats {
        let mut seen = HashSet::new();
        let mut stats = ScanStats::default();
        let inbox = self.config.inbox.clone();
        self.walk_files(&inbox, now, &mut seen, &mut stats);
        self.candidates.retain(|path, _| seen.contains(path));
        self.reported.retain(|path, _| seen.contains(path));
        stats.files = seen.len();
        stats
    }

    /// Verarbeitet einen Pfad aus einem FS-Event: Dateien werden Kandidaten, Verzeichnisse
    /// (z. B. während des Kopierens neu angelegt) werden rekursiv eingelesen.
    pub fn observe_path(&mut self, path: &Path, now: Instant) {
        if self.relpath(path).is_none() {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(path) else {
            // Verschwunden: Kandidat fällt beim nächsten `poll` heraus.
            return;
        };
        if meta.is_dir() {
            let mut seen = HashSet::new();
            self.walk_files(path, now, &mut seen, &mut ScanStats::default());
        } else if meta.is_file() {
            self.observe_file(path, &meta, now);
        }
    }

    /// Prüft alle Kandidaten und liefert die, die jetzt stabil sind. Jede Datei wird nur
    /// einmal geliefert.
    pub fn poll(&mut self, now: Instant) -> Vec<StableFile> {
        let mut stable = Vec::new();
        let mut gone = Vec::new();
        for (path, candidate) in &mut self.candidates {
            let meta = match fs::symlink_metadata(path) {
                Ok(meta) if meta.is_file() => meta,
                _ => {
                    gone.push(path.clone());
                    continue;
                }
            };
            let fingerprint = Fingerprint::of(&meta);
            if fingerprint != candidate.fingerprint {
                candidate.fingerprint = fingerprint;
                candidate.unchanged_since = now;
            } else if now.saturating_duration_since(candidate.unchanged_since)
                >= self.config.stability_period
            {
                stable.push(path.clone());
            }
        }
        for path in gone {
            self.candidates.remove(&path);
        }
        let mut result = Vec::with_capacity(stable.len());
        for path in stable {
            let Some(candidate) = self.candidates.remove(&path) else {
                continue;
            };
            let Some(inbox_relpath) = self.relpath(&path) else {
                continue;
            };
            self.reported.insert(path.clone(), candidate.fingerprint);
            result.push(StableFile {
                path,
                inbox_relpath,
            });
        }
        result.sort_by(|a, b| a.inbox_relpath.cmp(&b.inbox_relpath));
        result
    }

    /// Entfernt Unterordner, die seit mindestens [`WatcherConfig::cleanup_delay`] leer sind
    /// (abgesehen von Systemdateien wie `.DS_Store` oder `._*`, die mit entfernt werden).
    /// Die Inbox selbst bleibt immer bestehen, ebenso Ordner aus
    /// [`WatcherConfig::protected_dirs`] und deren übergeordnete Ordner. Liefert die entfernten Ordner.
    pub fn cleanup(&mut self, now: Instant) -> Vec<PathBuf> {
        let mut removed = Vec::new();
        let mut still_empty = HashSet::new();
        let inbox = self.config.inbox.clone();
        if let Ok(entries) = fs::read_dir(&inbox) {
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_dir() && !is_hidden(&entry.file_name()) {
                    self.cleanup_dir(&entry.path(), now, &mut still_empty, &mut removed);
                }
            }
        }
        self.empty_since
            .retain(|path, _| still_empty.contains(path));
        removed
    }

    /// Prüft einen Unterordner rekursiv (tiefste zuerst). Liefert `true`, wenn er danach
    /// leer im Sinne des Aufräumens ist oder entfernt wurde.
    fn cleanup_dir(
        &mut self,
        dir: &Path,
        now: Instant,
        still_empty: &mut HashSet<PathBuf>,
        removed: &mut Vec<PathBuf>,
    ) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        let mut empty = true;
        let mut system_files = Vec::new();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                empty = false;
                continue;
            };
            let name = entry.file_name();
            let path = entry.path();
            if file_type.is_dir() && !is_hidden(&name) {
                if !self.cleanup_dir(&path, now, still_empty, removed) {
                    empty = false;
                }
            } else if file_type.is_file() && name.to_str().is_some_and(is_removable_system_file) {
                system_files.push(path);
            } else {
                empty = false;
            }
        }
        if !empty {
            return false;
        }
        // Protected folders stay even when empty; returning `false` keeps their parents too.
        if self
            .relpath(dir)
            .is_some_and(|rel| self.config.protected_dirs.is_protected(&rel))
        {
            return false;
        }
        let since = *self.empty_since.entry(dir.to_path_buf()).or_insert(now);
        if now.saturating_duration_since(since) < self.config.cleanup_delay {
            still_empty.insert(dir.to_path_buf());
            return true;
        }
        for file in &system_files {
            if let Err(err) = fs::remove_file(file) {
                debug!(path = %file.display(), error = %err, "Systemdatei nicht entfernt");
            }
        }
        // `remove_dir` (nicht `remove_dir_all`): schlägt fehl, falls inzwischen etwas
        // Neues im Ordner liegt.
        match fs::remove_dir(dir) {
            Ok(()) => {
                info!(path = %dir.display(), "leeren Inbox-Unterordner entfernt");
                removed.push(dir.to_path_buf());
                true
            }
            Err(err) => {
                debug!(path = %dir.display(), error = %err, "Unterordner nicht entfernt");
                false
            }
        }
    }

    fn walk_files(
        &mut self,
        dir: &Path,
        now: Instant,
        seen: &mut HashSet<PathBuf>,
        stats: &mut ScanStats,
    ) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => {
                stats.unreadable_dirs += 1;
                if self.logged.insert(dir.to_path_buf()) {
                    warn!(path = %dir.display(), error = %err, "inbox directory not readable");
                }
                return;
            }
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                if is_hidden(&entry.file_name()) {
                    if self.logged.insert(path.clone()) {
                        debug!(path = %path.display(), reason = ?IgnoreReason::HiddenFolder, "inbox folder ignored");
                    }
                    continue;
                }
                self.walk_files(&path, now, seen, stats);
            } else if file_type.is_file()
                && let Ok(meta) = entry.metadata()
            {
                match self.observe_file(&path, &meta, now) {
                    Observed::Ignored => stats.ignored += 1,
                    Observed::Known => {
                        seen.insert(path);
                    }
                    Observed::New => {
                        stats.new_candidates += 1;
                        seen.insert(path);
                    }
                }
            }
            // Symlinks und Sonderdateien werden nicht verfolgt.
        }
    }

    /// Nimmt eine Datei als Kandidaten auf.
    fn observe_file(&mut self, path: &Path, meta: &Metadata, now: Instant) -> Observed {
        let reason = match self.relpath(path) {
            None => Some(IgnoreReason::NonUtf8),
            Some(relpath) => ignore_reason(&relpath),
        };
        if let Some(reason) = reason {
            if self.logged.insert(path.to_path_buf()) {
                debug!(path = %path.display(), ?reason, "inbox file ignored");
            }
            return Observed::Ignored;
        }
        let fingerprint = Fingerprint::of(meta);
        if let Some(reported) = self.reported.get(path) {
            if reported.same_file(&fingerprint) {
                return Observed::Known;
            }
            // Neue Datei unter einem bereits gemeldeten Namen.
            self.reported.remove(path);
        }
        if self.candidates.contains_key(path) {
            return Observed::Known;
        }
        self.candidates.insert(
            path.to_path_buf(),
            Candidate {
                fingerprint,
                unchanged_since: now,
            },
        );
        Observed::New
    }

    /// Relativer Pfad mit `/` als Trenner, oder `None` außerhalb der Inbox, für die Inbox
    /// selbst und für Namen, die kein gültiges UTF-8 sind.
    fn relpath(&self, path: &Path) -> Option<String> {
        let rel = path.strip_prefix(&self.config.inbox).ok()?;
        let mut parts = Vec::new();
        for component in rel.components() {
            match component {
                Component::Normal(part) => parts.push(part.to_str()?),
                _ => return None,
            }
        }
        if parts.is_empty() {
            return None;
        }
        Some(parts.join("/"))
    }
}

/// Ergebnis von [`InboxTracker::observe_file`].
enum Observed {
    Ignored,
    /// Schon bekannt (Kandidat oder gemeldet).
    Known,
    New,
}

fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

/// Grund, aus dem der Pfad ignoriert wird (Dateiname oder versteckter Ordner auf dem Weg).
pub fn ignore_reason(relpath: &str) -> Option<IgnoreReason> {
    let mut parts = relpath.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() {
            if part.starts_with('.') {
                return Some(IgnoreReason::HiddenFolder);
            }
        } else if !is_ignored_name(part) {
            return None;
        } else {
            let lower = part.to_ascii_lowercase();
            return Some(
                if part.starts_with("._")
                    || part == ".DS_Store"
                    || lower == "thumbs.db"
                    || lower == "desktop.ini"
                {
                    IgnoreReason::SystemFile
                } else if part.starts_with('.') {
                    IgnoreReason::Hidden
                } else {
                    IgnoreReason::PartialCopy
                },
            );
        }
    }
    Some(IgnoreReason::Hidden)
}

/// Startet den Watcher in einem eigenen Thread und liefert die stabilen Dateien.
///
/// Fällt `notify` aus (z. B. Limit für inotify-Watches erreicht), läuft der Watcher allein
/// mit dem Vollscan weiter. Der Thread endet, sobald der Empfänger verworfen wird.
pub fn spawn(config: WatcherConfig) -> Result<mpsc::Receiver<StableFile>, WatcherError> {
    let inbox_meta = fs::metadata(&config.inbox).map_err(|source| WatcherError::Inbox {
        path: config.inbox.clone(),
        source,
    })?;
    if !inbox_meta.is_dir() {
        return Err(WatcherError::Inbox {
            path: config.inbox.clone(),
            source: io::Error::new(io::ErrorKind::NotADirectory, "kein Verzeichnis"),
        });
    }

    let (tx, rx) = mpsc::channel(64);
    thread::Builder::new()
        .name("inbox-watcher".into())
        .spawn(move || {
            // A panic closes the channel; the receiver side reports the outage.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(config, tx)));
            if let Err(payload) = result {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                tracing::error!(panic = %msg, "inbox watcher thread panicked");
            }
        })
        .map_err(WatcherError::Thread)?;
    Ok(rx)
}

/// Höchstzahl an FS-Events, die vor der nächsten Stabilitätsprüfung verarbeitet werden.
const MAX_EVENTS_PER_ROUND: usize = 1024;

fn run(config: WatcherConfig, tx: mpsc::Sender<StableFile>) {
    let (event_tx, event_rx) = std_mpsc::channel::<notify::Result<notify::Event>>();
    // Der Watcher muss so lange leben wie die Schleife.
    let _watcher = match notify::recommended_watcher(move |event| {
        let _ = event_tx.send(event);
    })
    .and_then(|mut watcher| {
        watcher.watch(&config.inbox, RecursiveMode::Recursive)?;
        Ok(watcher)
    }) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            warn!(error = %err, "FS-Events nicht verfügbar, nur Vollscan aktiv");
            None
        }
    };

    info!(inbox = %config.inbox.display(), "Inbox-Watcher gestartet");
    let poll_interval = config.poll_interval;
    let full_scan_interval = config.full_scan_interval;
    let mut tracker = InboxTracker::new(config);
    let start = Instant::now();
    let mut last_scan = ScanStats::default();
    log_scan(&tracker.full_scan(start), &mut last_scan, true);
    let mut next_full_scan = start + full_scan_interval;
    let mut next_poll = start + poll_interval;

    loop {
        if tx.is_closed() {
            break;
        }
        let timeout = next_poll.saturating_duration_since(Instant::now());
        let mut rescan = false;
        match event_rx.recv_timeout(timeout) {
            Ok(event) => {
                handle_event(&mut tracker, event, &mut rescan);
                // Weitere bereits anstehende Events gleich mitnehmen, aber begrenzt, damit
                // eine Event-Flut die Stabilitätsprüfung nicht aushungert.
                for event in event_rx.try_iter().take(MAX_EVENTS_PER_ROUND) {
                    handle_event(&mut tracker, event, &mut rescan);
                }
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
            // Kein Watcher (mehr): nur noch Vollscan.
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                thread::sleep(timeout);
            }
        }

        let now = Instant::now();
        if rescan || now >= next_full_scan {
            log_scan(&tracker.full_scan(now), &mut last_scan, false);
            tracker.cleanup(now);
            next_full_scan = now + full_scan_interval;
        }
        if now >= next_poll {
            for file in tracker.poll(now) {
                debug!(inbox_relpath = %file.inbox_relpath, "stabile Datei gefunden");
                if tx.blocking_send(file).is_err() {
                    return;
                }
            }
            next_poll = now + poll_interval;
        }
    }
    debug!("Inbox-Watcher beendet");
}

/// Summary of a full scan: `info` on the first scan and whenever something changed, else `debug`.
fn log_scan(stats: &ScanStats, last: &mut ScanStats, first: bool) {
    let changed = stats.files != last.files
        || stats.ignored != last.ignored
        || stats.unreadable_dirs != last.unreadable_dirs
        || stats.new_candidates > 0;
    if first || changed {
        info!(
            files = stats.files,
            new_candidates = stats.new_candidates,
            ignored = stats.ignored,
            unreadable_dirs = stats.unreadable_dirs,
            "inbox full scan"
        );
    } else {
        debug!(files = stats.files, "inbox full scan, unchanged");
    }
    *last = *stats;
}

fn handle_event(
    tracker: &mut InboxTracker,
    event: notify::Result<notify::Event>,
    rescan: &mut bool,
) {
    match event {
        Ok(event) => {
            if event.need_rescan() {
                *rescan = true;
            }
            // Lesezugriffe (auch die des Watchers selbst) und Löschungen bringen nichts
            // Neues; Verschwundenes bemerken `poll` und der Vollscan.
            if matches!(event.kind, EventKind::Access(_) | EventKind::Remove(_)) {
                return;
            }
            let now = Instant::now();
            for path in &event.paths {
                tracker.observe_path(path, now);
            }
        }
        Err(err) => {
            warn!(error = %err, "Fehler vom FS-Watcher, Vollscan folgt");
            *rescan = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STABLE: Duration = Duration::from_secs(10);
    const CLEANUP: Duration = Duration::from_secs(60);

    fn setup() -> (tempfile::TempDir, InboxTracker) {
        let dir = tempfile::tempdir().unwrap();
        let config = WatcherConfig {
            stability_period: STABLE,
            cleanup_delay: CLEANUP,
            ..WatcherConfig::new(dir.path())
        };
        (dir, InboxTracker::new(config))
    }

    fn write(root: &Path, rel: &str, content: &[u8]) -> PathBuf {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn append(path: &Path, content: &[u8]) {
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(content).unwrap();
    }

    fn relpaths(files: &[StableFile]) -> Vec<&str> {
        files.iter().map(|f| f.inbox_relpath.as_str()).collect()
    }

    #[test]
    fn ignored_names() {
        for name in [
            ".DS_Store",
            "._Lied.mp4",
            ".hidden.mp4",
            "Thumbs.db",
            "thumbs.db",
            "desktop.ini",
            "Desktop.ini",
            "video.mp4.part",
            "video.MP4.PART",
            "video.tmp",
        ] {
            assert!(is_ignored_name(name), "{name} sollte ignoriert werden");
        }
        for name in ["Lena Muster - Sommerlied.mp4", "a.mkv", "part.mp4", "tmp"] {
            assert!(
                !is_ignored_name(name),
                "{name} sollte nicht ignoriert werden"
            );
        }
        assert!(ignore_reason(".Trashes/501/video.mp4").is_some());
        assert!(ignore_reason("a/.hidden/video.mp4").is_some());
        assert!(ignore_reason("a/b/video.mp4").is_none());
    }

    #[test]
    fn ignore_reason_covers_all_reasons() {
        assert_eq!(ignore_reason(".hidden.mp4"), Some(IgnoreReason::Hidden));
        assert_eq!(
            ignore_reason("a/.hidden/v.mp4"),
            Some(IgnoreReason::HiddenFolder)
        );
        for name in ["._v.mp4", ".DS_Store", "Thumbs.db", "desktop.ini"] {
            assert_eq!(
                ignore_reason(name),
                Some(IgnoreReason::SystemFile),
                "{name}"
            );
        }
        for name in ["v.mp4.part", "v.TMP"] {
            assert_eq!(
                ignore_reason(name),
                Some(IgnoreReason::PartialCopy),
                "{name}"
            );
        }
        assert_eq!(ignore_reason("a/v.mp4"), None);
    }

    #[test]
    fn full_scan_reports_stats() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        write(root, "a.mp4", b"1");
        write(root, "sub/b.mkv", b"2");
        write(root, "sub/._b.mkv", b"x");
        write(root, "c.mp4.part", b"x");
        let t0 = Instant::now();
        let stats = tracker.full_scan(t0);
        assert_eq!(
            stats,
            ScanStats {
                files: 2,
                new_candidates: 2,
                ignored: 2,
                unreadable_dirs: 0
            }
        );
        // Second scan: nothing new.
        let stats = tracker.full_scan(t0);
        assert_eq!((stats.files, stats.new_candidates), (2, 0));
    }

    #[cfg(unix)]
    #[test]
    fn full_scan_counts_unreadable_dirs() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, mut tracker) = setup();
        let locked = dir.path().join("gesperrt");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // root can read anything; only assert when the directory is really unreadable.
        let unreadable = fs::read_dir(&locked).is_err();
        let stats = tracker.full_scan(Instant::now());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if unreadable {
            assert_eq!(stats.unreadable_dirs, 1);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nfd_file_is_reported_with_raw_relpath() {
        let (dir, mut tracker) = setup();
        let nfd = "Ku\u{308}nstler/Mu\u{308}ller.mp4";
        write(dir.path(), nfd, b"1");
        let t0 = Instant::now();
        tracker.full_scan(t0);
        let files = tracker.poll(t0 + STABLE);
        assert_eq!(relpaths(&files), [nfd]);
    }

    #[test]
    fn multiple_levels_with_relpath() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        write(root, "top.mp4", b"1");
        write(root, "Konzerte/2024/Lena Muster - Sommerlied.mp4", b"2");
        write(root, "a/b/c/d/deep.mkv", b"3");

        let t0 = Instant::now();
        tracker.full_scan(t0);
        assert!(tracker.poll(t0).is_empty());
        assert!(tracker.poll(t0 + STABLE / 2).is_empty());

        let files = tracker.poll(t0 + STABLE);
        assert_eq!(
            relpaths(&files),
            [
                "Konzerte/2024/Lena Muster - Sommerlied.mp4",
                "a/b/c/d/deep.mkv",
                "top.mp4"
            ]
        );
        assert_eq!(
            files[0].path,
            root.join("Konzerte/2024/Lena Muster - Sommerlied.mp4")
        );
    }

    #[test]
    fn growing_file_is_reported_only_after_it_stops_changing() {
        let (dir, mut tracker) = setup();
        let path = write(dir.path(), "slow.mp4", b"x");
        let t0 = Instant::now();
        tracker.observe_path(&path, t0);

        // Die Datei wächst bei jeder Prüfung weiter: nie stabil.
        let mut t = t0;
        for _ in 0..5 {
            t += STABLE;
            append(&path, b"more");
            assert!(tracker.poll(t).is_empty());
        }
        // Kopieren beendet.
        assert!(tracker.poll(t + STABLE / 2).is_empty());
        let files = tracker.poll(t + STABLE);
        assert_eq!(relpaths(&files), ["slow.mp4"]);
    }

    #[test]
    fn folder_created_during_copy_is_picked_up() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        let t0 = Instant::now();
        tracker.full_scan(t0);

        // Neuer Ordnerbaum entsteht; nur das Event für den obersten Ordner kommt an
        // (die Unterordner waren noch nicht überwacht).
        write(root, "Neu/Unterordner/clip.mp4", b"1");
        write(root, "Neu/clip2.mp4", b"2");
        tracker.observe_path(&root.join("Neu"), t0);

        let files = tracker.poll(t0 + STABLE);
        assert_eq!(
            relpaths(&files),
            ["Neu/Unterordner/clip.mp4", "Neu/clip2.mp4"]
        );
    }

    #[test]
    fn full_scan_finds_files_whose_event_was_lost() {
        let (dir, mut tracker) = setup();
        let t0 = Instant::now();
        tracker.full_scan(t0);
        // Kein `observe_path`: das FS-Event ging verloren.
        write(dir.path(), "x/verloren.mp4", b"1");
        assert!(tracker.poll(t0 + STABLE).is_empty());

        let t1 = t0 + STABLE;
        tracker.full_scan(t1);
        let files = tracker.poll(t1 + STABLE);
        assert_eq!(relpaths(&files), ["x/verloren.mp4"]);
    }

    #[test]
    fn no_file_is_reported_twice() {
        let (dir, mut tracker) = setup();
        let path = write(dir.path(), "a/once.mp4", b"1");
        let t0 = Instant::now();
        tracker.full_scan(t0);
        tracker.observe_path(&path, t0);
        tracker.observe_path(&dir.path().join("a"), t0);
        assert_eq!(tracker.poll(t0 + STABLE).len(), 1);

        // Weitere Events und Vollscans, Ingest hat die Datei noch nicht übernommen.
        let mut t = t0 + STABLE;
        for _ in 0..3 {
            t += STABLE;
            tracker.observe_path(&path, t);
            tracker.full_scan(t);
            assert!(tracker.poll(t).is_empty());
            assert!(tracker.poll(t + STABLE * 2).is_empty());
        }
    }

    #[test]
    fn new_file_with_same_name_after_takeover_is_reported() {
        let (dir, mut tracker) = setup();
        let path = write(dir.path(), "clip.mp4", b"1");
        let t0 = Instant::now();
        tracker.full_scan(t0);
        assert_eq!(tracker.poll(t0 + STABLE).len(), 1);

        // Ingest übernimmt per rename, danach landet eine neue Datei gleichen Namens.
        let work = tempfile::tempdir().unwrap();
        fs::rename(&path, work.path().join("original.mp4")).unwrap();
        write(dir.path(), "clip.mp4", b"neu");

        let t1 = t0 + STABLE * 2;
        tracker.observe_path(&path, t1);
        assert_eq!(relpaths(&tracker.poll(t1 + STABLE)), ["clip.mp4"]);
    }

    #[test]
    fn macos_companion_and_system_files_are_ignored() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        for rel in [
            ".DS_Store",
            "._video.mp4",
            "Ordner/.DS_Store",
            "Ordner/._video.mp4",
            "Ordner/Thumbs.db",
            "Ordner/desktop.ini",
            "Ordner/.versteckt.mp4",
            "Ordner/kopie.mp4.part",
            "Ordner/kopie.tmp",
            ".Trashes/501/alt.mp4",
        ] {
            let path = write(root, rel, b"x");
            tracker.observe_path(&path, Instant::now());
        }
        write(root, "Ordner/video.mp4", b"echt");
        let t0 = Instant::now();
        tracker.full_scan(t0);
        let files = tracker.poll(t0 + STABLE);
        assert_eq!(relpaths(&files), ["Ordner/video.mp4"]);
    }

    #[test]
    fn empty_subfolders_are_removed_after_delay_but_not_the_inbox() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        write(root, ".DS_Store", b"x");
        write(root, "Konzerte/2024/.DS_Store", b"x");
        write(root, "Konzerte/2024/._clip.mp4", b"x");
        write(root, "Konzerte/Thumbs.db", b"x");
        fs::create_dir_all(root.join("Leer/Tiefer")).unwrap();

        let t0 = Instant::now();
        assert!(tracker.cleanup(t0).is_empty());
        assert!(tracker.cleanup(t0 + CLEANUP / 2).is_empty());
        let mut removed = tracker.cleanup(t0 + CLEANUP);
        removed.sort();
        assert_eq!(
            removed,
            [
                root.join("Konzerte"),
                root.join("Konzerte/2024"),
                root.join("Leer"),
                root.join("Leer/Tiefer"),
            ]
        );
        assert!(root.is_dir(), "Inbox bleibt bestehen");
        assert!(
            root.join(".DS_Store").exists(),
            "Inbox selbst wird nicht angefasst"
        );
        assert!(!root.join("Konzerte").exists());
    }

    #[test]
    fn cleanup_keeps_folders_with_content() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        write(root, "mitvideo/sub/clip.mp4", b"x");
        write(root, "kopiert/clip.mp4.part", b"x");
        write(root, "versteckt/.wichtig", b"x");
        fs::create_dir_all(root.join("versteckter_ordner/.git")).unwrap();
        write(root, "gemischt/.DS_Store", b"x");
        write(root, "gemischt/leer/.DS_Store", b"x");
        write(root, "gemischt/voll/a.mkv", b"x");

        let t0 = Instant::now();
        tracker.cleanup(t0);
        let removed = tracker.cleanup(t0 + CLEANUP);
        assert_eq!(removed, [root.join("gemischt/leer")]);
        for rel in [
            "mitvideo/sub/clip.mp4",
            "kopiert/clip.mp4.part",
            "versteckt/.wichtig",
            "versteckter_ordner/.git",
            "gemischt/.DS_Store",
            "gemischt/voll/a.mkv",
        ] {
            assert!(root.join(rel).exists(), "{rel} muss bleiben");
        }
    }

    #[test]
    fn protected_folders_and_their_parents_are_kept() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        tracker.config.protected_dirs.set_configured([
            "Downloads/Movies",
            "Sync/*",
            "NFD-Gruppe/Mädchen",
        ]);
        for rel in [
            "Downloads/Movies",
            "Downloads/Other",
            "Sync/a/deep",
            "Sync/b",
            "Ma\u{308}dchen",
            "NFD-Gruppe/Ma\u{308}dchen",
            "Elsewhere",
        ] {
            fs::create_dir_all(root.join(rel)).unwrap();
        }
        write(root, "Downloads/Movies/.DS_Store", b"x");

        let t0 = Instant::now();
        tracker.cleanup(t0);
        let mut removed = tracker.cleanup(t0 + CLEANUP);
        removed.sort();
        assert_eq!(
            removed,
            [
                root.join("Downloads/Other"),
                root.join("Elsewhere"),
                root.join("Ma\u{308}dchen"),
                root.join("Sync/a/deep"),
            ]
        );
        for rel in [
            "Downloads",
            "Downloads/Movies",
            "Sync",
            "Sync/a",
            "Sync/b",
            "NFD-Gruppe/Ma\u{308}dchen",
        ] {
            assert!(root.join(rel).is_dir(), "{rel} must stay");
        }
    }

    #[test]
    fn removing_protection_takes_effect_live_with_a_fresh_delay() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        let handle = tracker.config.protected_dirs.clone();
        handle.set_configured(["Keep"]);
        fs::create_dir_all(root.join("Keep")).unwrap();

        let t0 = Instant::now();
        tracker.cleanup(t0);
        assert!(tracker.cleanup(t0 + CLEANUP * 2).is_empty());

        handle.set_configured(Vec::<String>::new());
        let t1 = t0 + CLEANUP * 3;
        assert!(
            tracker.cleanup(t1).is_empty(),
            "delay starts when protection ends"
        );
        assert_eq!(tracker.cleanup(t1 + CLEANUP), [root.join("Keep")]);
    }

    #[test]
    fn cleanup_waits_again_when_folder_gets_content() {
        let (dir, mut tracker) = setup();
        let root = dir.path();
        fs::create_dir_all(root.join("Ordner")).unwrap();
        let t0 = Instant::now();
        tracker.cleanup(t0);

        // Datei kommt, wird übernommen (weg), Ordner ist wieder leer: Wartezeit beginnt neu.
        let path = write(root, "Ordner/clip.mp4", b"x");
        tracker.cleanup(t0 + CLEANUP / 2);
        fs::remove_file(&path).unwrap();
        let t1 = t0 + CLEANUP;
        assert!(tracker.cleanup(t1).is_empty());
        assert!(tracker.cleanup(t1 + CLEANUP / 2).is_empty());
        assert_eq!(tracker.cleanup(t1 + CLEANUP), [root.join("Ordner")]);
    }

    #[test]
    fn spawn_rejects_missing_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let err = spawn(WatcherConfig::new(dir.path().join("fehlt"))).unwrap_err();
        assert!(matches!(err, WatcherError::Inbox { .. }));
    }

    /// Ende-zu-Ende mit echtem `notify`: Datei in neuem Unterordner, langsam geschrieben.
    #[tokio::test]
    async fn spawned_watcher_reports_stable_files_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        write(&root, "vorher/alt.mp4", b"alt");
        let config = WatcherConfig {
            stability_period: Duration::from_millis(300),
            full_scan_interval: Duration::from_millis(500),
            poll_interval: Duration::from_millis(50),
            cleanup_delay: Duration::from_secs(3600),
            ..WatcherConfig::new(&root)
        };
        let mut rx = spawn(config).unwrap();

        let writer_root = root.clone();
        let writer = tokio::task::spawn_blocking(move || {
            let path = write(&writer_root, "neu/a/b/clip.mp4", b"0");
            for _ in 0..5 {
                thread::sleep(Duration::from_millis(100));
                append(&path, b"0123456789");
            }
            write(&writer_root, "neu/._clip.mp4", b"x");
        });

        let mut got = Vec::new();
        for _ in 0..2 {
            let file = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("Timeout")
                .expect("Kanal offen");
            got.push(file);
        }
        writer.await.unwrap();
        got.sort_by(|a, b| a.inbox_relpath.cmp(&b.inbox_relpath));
        assert_eq!(relpaths(&got), ["neu/a/b/clip.mp4", "vorher/alt.mp4"]);
        assert_eq!(fs::metadata(&got[0].path).unwrap().len(), 51);

        // Keine weitere Meldung, auch nicht nach mehreren Vollscans.
        let more = tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await;
        assert!(more.is_err(), "unerwartete Meldung: {more:?}");
    }
}
