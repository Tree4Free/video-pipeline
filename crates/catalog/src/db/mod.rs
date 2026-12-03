//! Datenzugriffsschicht für `catalog.db` (Design-Doc 8.1–8.3).
//!
//! - **Ein Schreiber:** Alle Schreibzugriffe laufen über [`Writer`], einen dedizierten
//!   Thread mit genau einer Verbindung, der Aufträge über einen Channel abarbeitet.
//! - **Mehrere Leser:** [`Readers`] verwaltet einen kleinen Pool schreibgeschützter
//!   Verbindungen. Dank WAL blockieren Leser den Schreiber nicht.
//! - **Repository-Funktionen** in den Untermodulen nehmen `&Connection` entgegen und sind
//!   damit unabhängig davon, ob sie im Writer, in einem Leser oder in einem Test laufen.
//!   Eine [`rusqlite::Transaction`] dereferenziert auf `Connection`, sie können also auch
//!   innerhalb einer Transaktion aufgerufen werden (siehe [`Writer::transaction`]).

pub mod artists;
pub mod config_revisions;
pub mod dashboard;
pub mod duplicates;
pub mod events;
pub mod frames;
pub mod logs;
pub mod migrations;
pub mod rejects;
pub mod sort_info;
pub mod stalled;
pub mod trash;
pub mod videos;

mod query;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Transaction};

pub use query::{Page, PageRequest, SortDirection};

/// Wartezeit, bis eine Verbindung bei gesperrter Datenbank aufgibt.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Standardgröße des Lese-Pools.
pub const DEFAULT_READERS: usize = 4;

/// Fehler der Datenzugriffsschicht.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database schema version {found} is newer than supported version {supported}")]
    SchemaTooNew { found: u32, supported: u32 },
    #[error("invalid value {value:?} in column {column}")]
    InvalidValue { column: &'static str, value: String },
    #[error("database writer has stopped")]
    WriterStopped,
    #[error("database task failed: {0}")]
    Task(String),
}

pub type Result<T, E = DbError> = std::result::Result<T, E>;

/// Wo die Datenbank liegt.
#[derive(Debug, Clone)]
enum Location {
    File(PathBuf),
    /// Benannte In-Memory-Datenbank mit Shared Cache (nur für Tests).
    Memory(String),
}

impl Location {
    fn open(&self, flags: OpenFlags) -> rusqlite::Result<Connection> {
        match self {
            Location::File(path) => Connection::open_with_flags(path, flags),
            Location::Memory(uri) => Connection::open_with_flags(
                uri,
                flags | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_SHARED_CACHE,
            ),
        }
    }
}

/// Setzt die Pragmas, die jede Verbindung braucht.
fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

/// Öffnet die Schreibverbindung: WAL, `synchronous=NORMAL`, Fremdschlüssel, `busy_timeout`.
fn open_writer_connection(location: &Location) -> Result<Connection> {
    let conn = location.open(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
    configure(&conn)?;
    if matches!(location, Location::File(_)) {
        let mode: String =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            tracing::warn!(journal_mode = %mode, "WAL mode could not be enabled");
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
    }
    Ok(conn)
}

fn open_reader_connection(location: &Location) -> Result<Connection> {
    let conn = location.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    configure(&conn)?;
    conn.pragma_update(None, "query_only", "ON")?;
    Ok(conn)
}

/// Öffnet `catalog.db` (legt sie bei Bedarf an), führt die Migrationen aus und startet den
/// Writer-Thread. Liefert den Schreib-Handle und den Lese-Pool.
pub fn open(path: impl AsRef<Path>, readers: usize) -> Result<(Writer, Readers)> {
    open_location(Location::File(path.as_ref().to_path_buf()), readers)
}

/// Wie [`open`], aber mit einer frischen, benannten In-Memory-Datenbank, die sich Writer
/// und Leser teilen. Gedacht für Tests.
pub fn open_in_memory(readers: usize) -> Result<(Writer, Readers)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let uri = format!(
        "file:vp-catalog-mem-{}-{n}?mode=memory&cache=shared",
        std::process::id()
    );
    open_location(Location::Memory(uri), readers)
}

fn open_location(location: Location, readers: usize) -> Result<(Writer, Readers)> {
    let mut conn = open_writer_connection(&location)?;
    migrations::migrate(&mut conn)?;
    let writer = Writer::spawn(conn)?;
    let readers = Readers::new(location, readers.max(1));
    Ok((writer, readers))
}

type Job = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

/// Einziger Schreiber der Datenbank. Klonbar; alle Klone teilen sich denselben Thread.
/// Der Thread endet, wenn der letzte Klon fallen gelassen wird.
#[derive(Clone)]
pub struct Writer {
    tx: mpsc::Sender<Job>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer").finish_non_exhaustive()
    }
}

impl Writer {
    /// Startet den Writer-Thread mit einer bereits konfigurierten und migrierten Verbindung.
    pub fn spawn(mut conn: Connection) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let handle = std::thread::Builder::new()
            .name("catalog-db-writer".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job(&mut conn);
                }
                tracing::debug!("catalog db writer stopped");
            })
            .map_err(|e| DbError::Task(e.to_string()))?;
        Ok(Self {
            tx,
            thread: Arc::new(Mutex::new(Some(handle))),
        })
    }

    fn submit<F, R>(&self, f: F) -> Result<tokio::sync::oneshot::Receiver<Result<R>>>
    where
        F: FnOnce(&mut Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |conn| {
            // Der Empfänger kann schon weg sein (abgebrochener Aufrufer) – dann verwerfen.
            let _ = done_tx.send(f(conn));
        });
        self.tx.send(job).map_err(|_| DbError::WriterStopped)?;
        Ok(done_rx)
    }

    /// Führt `f` im Writer-Thread aus und wartet asynchron auf das Ergebnis.
    pub async fn call<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.submit(f)?.await.map_err(|_| DbError::WriterStopped)?
    }

    /// Wie [`Writer::call`], aber `f` läuft in einer Transaktion, die bei `Ok` committet
    /// und bei `Err` zurückgerollt wird.
    pub async fn transaction<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Transaction<'_>) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.call(move |conn| {
            let tx = conn.transaction()?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })
        .await
    }

    /// Blockierende Variante von [`Writer::call`] für Code außerhalb einer async-Laufzeit.
    /// Darf nicht aus einem async-Kontext aufgerufen werden.
    pub fn call_blocking<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.submit(f)?
            .blocking_recv()
            .map_err(|_| DbError::WriterStopped)?
    }

    /// Beendet den Writer, nachdem alle bereits eingereihten Aufträge erledigt sind, und
    /// wartet auf das Ende des Threads. Andere Klone können danach nicht mehr schreiben.
    pub fn shutdown(self) {
        let handle = self.thread.lock().ok().and_then(|mut h| h.take());
        drop(self.tx);
        if let Some(handle) = handle {
            // Andere Klone halten den Channel evtl. noch offen; dann nicht blockieren.
            if handle.is_finished() || Arc::strong_count(&self.thread) == 1 {
                let _ = handle.join();
            }
        }
    }
}

/// Pool schreibgeschützter Verbindungen. Klonbar.
#[derive(Clone)]
pub struct Readers {
    inner: Arc<ReadersInner>,
}

struct ReadersInner {
    location: Location,
    idle: Mutex<Vec<Connection>>,
    max_idle: usize,
}

impl std::fmt::Debug for Readers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Readers")
            .field("location", &self.inner.location)
            .field("max_idle", &self.inner.max_idle)
            .finish()
    }
}

impl Readers {
    fn new(location: Location, max_idle: usize) -> Self {
        Self {
            inner: Arc::new(ReadersInner {
                location,
                idle: Mutex::new(Vec::new()),
                max_idle,
            }),
        }
    }

    /// Führt `f` mit einer Leseverbindung aus (blockierend).
    pub fn read_blocking<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Connection) -> Result<R>,
    {
        let conn = self.checkout()?;
        let out = f(&conn);
        self.checkin(conn);
        out
    }

    /// Führt `f` mit einer Leseverbindung in `spawn_blocking` aus.
    pub async fn read<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Connection) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.read_blocking(f))
            .await
            .map_err(|e| DbError::Task(e.to_string()))?
    }

    fn checkout(&self) -> Result<Connection> {
        let pooled = self.inner.idle.lock().ok().and_then(|mut idle| idle.pop());
        match pooled {
            Some(conn) => Ok(conn),
            None => open_reader_connection(&self.inner.location),
        }
    }

    fn checkin(&self, conn: Connection) {
        if let Ok(mut idle) = self.inner.idle.lock()
            && idle.len() < self.inner.max_idle
        {
            idle.push(conn);
        }
    }
}

/// Aktueller Zeitpunkt als RFC-3339-Text mit Millisekunden in UTC – das Format aller
/// Zeitspalten (`created_at`, `updated_at`, …), damit Textvergleiche chronologisch sind.
pub fn now_rfc3339() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format_unix_millis(d.as_millis() as i64)
}

/// Formatiert Millisekunden seit der Unix-Epoche als `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn format_unix_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Civil-from-days (H. Hinnant), proleptischer gregorianischer Kalender.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        sod / 3600,
        (sod / 60) % 60,
        sod % 60
    )
}

#[cfg(test)]
pub(crate) mod testutil {
    use rusqlite::Connection;

    /// Frische In-Memory-Datenbank mit vollständigem Schema.
    pub fn conn() -> Connection {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        super::configure(&conn).expect("configure");
        super::migrations::migrate(&mut conn).expect("migrate");
        conn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps() {
        assert_eq!(format_unix_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_unix_millis(1_795_463_052_381),
            "2026-11-23T19:44:12.381Z"
        );
        assert_eq!(
            format_unix_millis(951_782_400_000),
            "2000-02-29T00:00:00.000Z"
        );
        assert_eq!(now_rfc3339().len(), 24);
    }

    #[test]
    fn file_db_uses_wal_and_foreign_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        let (writer, readers) = open(&path, 2).unwrap();
        let (mode, fk): (String, i64) = writer
            .call_blocking(|c| {
                let mode = c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                let fk = c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
                Ok((mode, fk))
            })
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        assert_eq!(fk, 1);
        let (fk, busy): (i64, i64) = readers
            .read_blocking(|c| {
                Ok((
                    c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?,
                    c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(fk, 1);
        assert_eq!(busy, BUSY_TIMEOUT.as_millis() as i64);
        writer.shutdown();
    }

    #[test]
    fn readers_are_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let (writer, readers) = open(dir.path().join("catalog.db"), 1).unwrap();
        let err = readers
            .read_blocking(|c| {
                c.execute("DELETE FROM events", [])?;
                Ok(())
            })
            .unwrap_err();
        assert!(matches!(err, DbError::Sqlite(_)), "{err}");
        writer.shutdown();
    }

    #[tokio::test]
    async fn writer_and_readers_share_database() {
        let dir = tempfile::tempdir().unwrap();
        let (writer, readers) = open(dir.path().join("catalog.db"), 2).unwrap();
        let ev = events::tests::sample_event("01JD7X0000000000000000000A", "corr-1");
        let inserted = writer.call(move |c| events::insert(c, &ev)).await.unwrap();
        assert!(inserted);
        let n = readers
            .read(|c| events::count(c, &events::EventFilter::default()))
            .await
            .unwrap();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn transaction_rolls_back_on_error() {
        let (writer, readers) = open_in_memory(1).unwrap();
        let res: Result<()> = writer
            .transaction(|tx| {
                let ev = events::tests::sample_event("01JD7X0000000000000000000B", "corr-1");
                events::insert(tx, &ev)?;
                Err(DbError::Task("boom".into()))
            })
            .await;
        assert!(res.is_err());
        let n = readers
            .read(|c| events::count(c, &events::EventFilter::default()))
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn shutdown_waits_for_queued_jobs() {
        let writer = Writer::spawn(testutil::conn()).unwrap();
        let clone = writer.clone();
        writer.shutdown();
        // Ein noch lebender Klon kann weiter schreiben.
        assert!(clone.call_blocking(|_| Ok(())).is_ok());
        clone.shutdown();
    }
}
