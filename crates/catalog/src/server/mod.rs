//! Start des HTTP-Servers (Design-Doc 8.1).

pub mod config;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use anyhow::Context;
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, SaltString};

use crate::api::auth::{Auth, AuthConfig};
use crate::api::{self, AppState};
use crate::db;
use crate::db::videos::SharedStuckPolicy;
use crate::live::progress::LiveProgress;
use crate::live::services::ServiceRegistry;
use crate::naming::{Naming, SharedNaming};
use crate::thumbnails::{FfmpegExtractor, ThumbnailService};
use config::ServerConfig;
use tokio_util::sync::CancellationToken;
use vp_common::config::ConfigWatch;
use vp_common::generated::{CatalogConfig, SorterConfig};
use vp_common::nats::query::NatsQueryClient;
use vp_common::paths::StorageRoot;

/// Erzeugt einen argon2id-PHC-String aus dem Passwort (ohne Zeilenende).
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::encode_b64(&rand::random::<[u8; 16]>())
        .map_err(|e| anyhow::anyhow!("salt: {e}"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hashing failed: {e}"))
}

/// `vp-catalog hash-password`: Passwort von stdin lesen, PHC-String ausgeben.
pub fn hash_password_from_stdin() -> anyhow::Result<()> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let password = line.trim_end_matches(['\r', '\n']);
    anyhow::ensure!(!password.is_empty(), "empty password");
    println!("{}", hash_password(password)?);
    Ok(())
}

/// Öffnet die Datenbank und bedient HTTP, bis `shutdown` ausgelöst wird (Signale behandelt
/// die gemeinsame Laufzeit).
pub async fn run(
    config: ServerConfig,
    storage_root: Option<StorageRoot>,
    shutdown: CancellationToken,
    js: Option<async_nats::jetstream::Context>,
    publisher: Option<vp_common::nats::Publisher>,
    nats: Option<async_nats::Client>,
    health: Option<vp_common::runtime::HealthHandle>,
) -> anyhow::Result<()> {
    if let Some(parent) = config.db.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    if let Some(b) = &config.backup {
        std::fs::create_dir_all(&b.dir)
            .with_context(|| format!("cannot create {}", b.dir.display()))?;
    }
    let (writer, readers) = db::open(&config.db, db::DEFAULT_READERS)
        .with_context(|| format!("cannot open {}", config.db.display()))?;
    let auth = Auth::new(
        AuthConfig {
            user: config.user.clone(),
            password_hash: config.password_hash.clone(),
            ttl: config.session_ttl,
            secure_cookie: config.secure_cookie,
        },
        Arc::new(SystemTime::now),
    );
    let readers = Arc::new(readers);
    let clock = crate::live::system_clock();
    let services = Arc::new(ServiceRegistry::new(
        clock.clone(),
        config.service_offline_factor,
    ));
    let progress = Arc::new(LiveProgress::new(readers.clone(), clock));
    // Sorter rules for alias keys and letter groups: defaults, then the configured values.
    let naming = SharedNaming::default();
    if let Some(js) = &js {
        naming.follow(
            ConfigWatch::<SorterConfig>::start(js.clone()).await?,
            shutdown.clone(),
        );
    }
    // Stuck-job rules: defaults, then `CatalogConfig.stuck_jobs` (live updates).
    let stuck = SharedStuckPolicy::default();
    if let Some(js) = &js {
        stuck.follow(
            ConfigWatch::<CatalogConfig>::start(js.clone()).await?,
            shutdown.clone(),
        );
    }
    // Log retention: defaults, then `CatalogConfig.logs` (live updates).
    let log_settings = crate::logs::SharedLogsSettings::default();
    if let Some(js) = &js {
        log_settings.follow(
            ConfigWatch::<CatalogConfig>::start(js.clone()).await?,
            shutdown.clone(),
        );
    }
    let log_bus = crate::logs::LogBus::default();
    let log_sink = crate::logs::Sink {
        writer: writer.clone(),
        readers: readers.clone(),
        bus: log_bus.clone(),
        inserted: Arc::default(),
    };
    let js_for_backup = js.clone();
    let has_nats = js.is_some();
    let started_wall = SystemTime::now();
    let events = crate::live::events::EventBus::default();
    let state = AppState {
        readers: readers.clone(),
        writer: writer.clone(),
        auth: Arc::new(auth),
        started_at: Instant::now(),
        commands: match publisher {
            Some(p) => Arc::new(api::commands::NatsCommandPublisher::new(p)),
            None => Arc::new(api::commands::UnavailableCommandPublisher::default()),
        },
        idempotency: Arc::default(),
        thumbnails: Arc::new(ThumbnailService::new(
            Arc::new(FfmpegExtractor::default()),
            config.thumb_dir.clone(),
            storage_root,
        )),
        stuck_policy: stuck,
        recheck: match &nats {
            Some(c) => Arc::new(api::recheck::QueryRecheck(NatsQueryClient::new(
                c.clone(),
                api::recheck::RECHECK_TIMEOUT,
            ))),
            None => Arc::new(api::recheck::NoNats),
        },
        progress: progress.clone(),
        services: services.clone(),
        config_store: match &js {
            Some(js) => Arc::new(crate::settings::NatsConfigStore::new(js.clone())),
            None => Arc::new(crate::settings::UnavailableStore),
        },
        naming: naming.clone(),
        events: events.clone(),
        logs: log_bus,
        ws: crate::api::ws::WsConfig::default(),
    };
    let watchdog_state = state.clone();
    if !config.web_dir.join("index.html").is_file() {
        tracing::warn!(web_dir = %config.web_dir.display(), "web UI not found; serving API only");
    }
    // Event-Konsum und Projektion (ohne NATS bleibt die HTTP-API nutzbar).
    let consumer = js.map(|js| {
        let (w, n, e, p, t) = (
            writer.clone(),
            naming.clone(),
            events.clone(),
            progress.clone(),
            shutdown.clone(),
        );
        tokio::spawn(async move {
            if let Err(e) = crate::projection::consumer::run(js, w, n, e, p, t, health).await {
                tracing::error!(error = %e, "event consumer stopped");
            }
        })
    });
    // Live-Daten (Heartbeats, Fortschritt); ohne NATS bleiben die Listen leer.
    let live = nats.clone().map(|client| {
        let (s, p, t) = (services, progress, shutdown.clone());
        tokio::spawn(async move {
            if let Err(e) = crate::live::subscriber::run(client, s, p, t).await {
                tracing::error!(error = %e, "live subscriber stopped");
            }
        })
    });
    // Forwarded application logs (`vp.log.batch.>`); without NATS the table stays empty.
    let log_ingest = nats.clone().map(|client| {
        let (sink, t) = (log_sink.clone(), shutdown.clone());
        tokio::spawn(async move {
            if let Err(e) = crate::logs::run(client, sink, t).await {
                tracing::error!(error = %e, "log ingest stopped");
            }
        })
    });
    // Retention runs without NATS too (the table can hold old records).
    let log_retention = crate::logs::spawn_retention(
        writer.clone(),
        log_settings,
        log_sink.inserted,
        crate::live::system_clock(),
        crate::logs::RetentionTiming::default(),
        shutdown.clone(),
    );
    // NATS-Abfragen (Hash-Export, Video, Künstlerliste) für andere Services.
    let responder = nats.map(|client| {
        let (r, t) = (readers.clone(), shutdown.clone());
        tokio::spawn(async move {
            if let Err(e) = crate::queries::run(client, r, t).await {
                tracing::error!(error = %e, "query responder stopped");
            }
        })
    });
    // Daily backup of catalog.db and the config bucket (only if a directory is configured).
    let backup = match &config.backup {
        Some(b) => Some(crate::backup::spawn(
            b.clone(),
            config.db.clone(),
            js_for_backup,
            shutdown.clone(),
        )),
        None => {
            tracing::info!("backup disabled (VP_CATALOG_BACKUP_DIR not set)");
            None
        }
    };
    // Orphaned-encode watchdog; it publishes commands, so it needs NATS.
    let watchdog = has_nats.then(|| {
        Arc::new(crate::watchdog::Watchdog::new(
            watchdog_state,
            crate::live::system_clock(),
            started_wall,
        ))
        .spawn(shutdown.clone())
    });
    let app = api::router(state, Some(config.web_dir.clone()));
    let listener = tokio::net::TcpListener::bind(config.bind)
        .await
        .with_context(|| format!("cannot bind {}", config.bind))?;
    tracing::info!(addr = %config.bind, "catalog listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown({
        let shutdown = shutdown.clone();
        async move { shutdown.cancelled().await }
    })
    .await?;
    shutdown.cancel();
    if let Some(c) = consumer {
        let _ = c.await;
    }
    if let Some(l) = live {
        let _ = l.await;
    }
    if let Some(l) = log_ingest {
        let _ = l.await;
    }
    let _ = log_retention.await;
    if let Some(r) = responder {
        let _ = r.await;
    }
    if let Some(b) = backup {
        let _ = b.await;
    }
    if let Some(w) = watchdog {
        let _ = w.await;
    }
    Ok(())
}

/// `vp-catalog rebuild`: Fachtabellen aus `events` neu aufbauen. Ohne `sorter_config` gelten
/// die Default-Regeln des Sorters, sonst die Regeln aus der JSON-Datei (Defaults überlagert).
pub fn rebuild_from_cli(
    db_path: &std::path::Path,
    sorter_config: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    let naming = match sorter_config {
        None => Naming::default(),
        Some(path) => {
            let raw =
                std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
            let cfg = vp_common::config::effective_config::<SorterConfig>(Some(&raw))
                .with_context(|| format!("invalid sorter config {}", path.display()))?;
            Naming::from(&cfg)
        }
    };
    let (writer, _readers) =
        db::open(db_path, 1).with_context(|| format!("cannot open {}", db_path.display()))?;
    let stats = writer.call_blocking(move |conn| {
        crate::projection::rebuild::rebuild(conn, &naming)
            .map_err(|e| db::DbError::Task(e.to_string()))
    })?;
    println!(
        "rebuilt from {} events ({} skipped)",
        stats.events, stats.skipped
    );
    writer.shutdown();
    Ok(())
}

/// Naming rules for a replay: file, else KV bucket, else defaults (logged).
async fn replay_naming(
    js: &async_nats::jetstream::Context,
    sorter_config: Option<&std::path::Path>,
) -> anyhow::Result<Naming> {
    use vp_common::config::{BUCKET, ServiceConfig};
    if let Some(path) = sorter_config {
        let raw = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        let cfg = vp_common::config::effective_config::<SorterConfig>(Some(&raw))
            .with_context(|| format!("invalid sorter config {}", path.display()))?;
        tracing::info!(path = %path.display(), "naming rules from file");
        return Ok(Naming::from(&cfg));
    }
    let raw = match js.get_key_value(BUCKET).await {
        Ok(store) => store.get(SorterConfig::KEY).await.ok().flatten(),
        Err(e) => {
            tracing::warn!(error = %e, "KV bucket not readable");
            None
        }
    };
    match raw {
        Some(raw) => {
            let cfg = vp_common::config::effective_config::<SorterConfig>(Some(&raw))
                .context("invalid sorter config in KV")?;
            tracing::info!("naming rules from KV bucket {BUCKET}");
            Ok(Naming::from(&cfg))
        }
        None => {
            tracing::info!("naming rules: sorter defaults (no sorter config found)");
            Ok(Naming::default())
        }
    }
}

/// `vp-catalog replay`: rebuilds an empty database from the stream. Does not start a
/// `Runtime` (no heartbeat, no HTTP) and writes nothing but the database.
pub async fn replay_from_cli(
    db_path: &std::path::Path,
    sorter_config: Option<&std::path::Path>,
    allow_partial: bool,
    batch: usize,
) -> anyhow::Result<()> {
    let cfg = vp_common::nats::NatsConfig::from_env("catalog-replay")?;
    let client = vp_common::nats::connect(&cfg).await?;
    let js = async_nats::jetstream::new(client);
    let naming = replay_naming(&js, sorter_config).await?;
    if let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let (writer, _readers) =
        db::open(db_path, 1).with_context(|| format!("cannot open {}", db_path.display()))?;
    let started = Instant::now();
    let result = crate::replay::run(
        &js,
        &writer,
        &naming,
        crate::replay::ReplayOptions {
            allow_partial,
            batch,
        },
    )
    .await;
    tokio::task::spawn_blocking(move || writer.shutdown()).await?;
    let stats = result?;
    println!(
        "replayed {} events ({} duplicates, {} invalid), {} videos, stream sequences {}..{}, {:.1}s",
        stats.events,
        stats.duplicates,
        stats.invalid,
        stats.videos,
        stats.first_seq,
        stats.last_seq,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// `vp-catalog backup --out <dir>`: one-off online backup, prints the file name.
pub fn backup_from_cli(db_path: &std::path::Path, out: &std::path::Path) -> anyhow::Result<()> {
    let path = crate::backup::backup_db(db_path, out, chrono::Utc::now())
        .with_context(|| format!("backup of {} failed", db_path.display()))?;
    println!("{}", path.display());
    Ok(())
}
