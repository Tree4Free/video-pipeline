//! Wiring of the modules.

use std::sync::Arc;

use anyhow::Context;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use vp_analyzer::Analyzer;
use vp_catalog::Db;
use vp_core::config::ServerConfig;
use vp_core::events::EventBus;
use vp_core::paths::StorageRoot;
use vp_core::probe::{FfprobeRunner, Prober};
use vp_extensions::Extensions;
use vp_hasher::Hasher;
use vp_hasher::api::ApiState;
use vp_matcher::MatchService;
use vp_sorter::Sorter;
use vp_sorter::remux::FfmpegTools;

use crate::hooks::ServerHooks;
use crate::tasks;

/// Crate version plus build commit, e.g. `0.1.0 (3f2a9c1e5b7d)`.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("VP_GIT_COMMIT"), ")");

/// Shared state of the running server.
#[derive(Debug, Clone)]
pub struct App {
    pub config: Arc<ServerConfig>,
    pub storage: StorageRoot,
    pub db: Db,
    pub bus: EventBus,
    pub hasher: Hasher,
    pub worker_api: ApiState,
    pub matcher: Arc<MatchService>,
    pub analyzer: Arc<Analyzer>,
    pub sorter: Arc<Sorter>,
    pub extensions: Extensions,
}

impl App {
    /// Prepares the storage layout and opens the database.
    pub fn open(config: ServerConfig) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&config.storage_root)
            .with_context(|| format!("creating storage root {}", config.storage_root.display()))?;
        let storage = StorageRoot::new(&config.storage_root)
            .with_context(|| format!("storage root {}", config.storage_root.display()))?;
        storage
            .ensure_layout()
            .context("creating the folder layout below the storage root")?;
        let db = Db::open(&config.database_path())
            .with_context(|| format!("opening {}", config.database_path().display()))?;
        let bus = EventBus::default();
        let hooks = Arc::new(ServerHooks {
            db: db.clone(),
            bus: bus.clone(),
            storage: storage.clone(),
        });
        let hasher = Hasher::new(
            db.clone(),
            bus.clone(),
            storage.clone(),
            hooks,
            VERSION,
            vp_hash_api::hashing::Tools {
                ffmpeg: config.tools.ffmpeg.clone(),
                ffprobe: config.tools.ffprobe.clone(),
            },
        );
        let matcher = MatchService::new(db.clone(), bus.clone());
        let analyzer = Analyzer::new(
            db.clone(),
            bus.clone(),
            storage.clone(),
            hasher.clone(),
            matcher.clone(),
            Prober::new(FfprobeRunner::new().with_binary(config.tools.ffprobe.clone())),
            std::env::var(vp_analyzer::inbox::PROTECTED_DIRS_ENV)
                .map(|v| vp_analyzer::inbox::split_list(&v))
                .unwrap_or_default(),
        );
        let sorter = Sorter::new(
            db.clone(),
            bus.clone(),
            storage.clone(),
            FfmpegTools::new(config.tools.ffmpeg.clone(), config.tools.ffprobe.clone()),
        );
        let extensions = Extensions::open(db.clone(), config.extensions_path())
            .context("starting the extension engine")?;
        Ok(Self {
            config: Arc::new(config),
            storage,
            db,
            bus,
            worker_api: ApiState::new(hasher.clone()),
            hasher,
            matcher,
            analyzer,
            sorter,
            extensions,
        })
    }
}

#[derive(Debug, Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: VERSION,
    })
}

/// HTTP routes.
pub fn router(app: App) -> Router {
    let web = vp_web::router(vp_web::WebState {
        db: app.db.clone(),
        bus: app.bus.clone(),
        storage: app.storage.clone(),
        hasher: app.hasher.clone(),
        worker_api: app.worker_api.clone(),
        matcher: app.matcher.clone(),
        analyzer: app.analyzer.clone(),
        sorter: app.sorter.clone(),
        extensions: app.extensions.clone(),
        extension_editor: app.config.extension_editor,
        version: VERSION,
    });
    Router::new()
        .route("/health", get(health))
        .nest(
            vp_hash_api::BASE_PATH,
            vp_hasher::api::router(app.worker_api.clone()),
        )
        .merge(web)
}

/// Runs the server until Ctrl-C or SIGTERM.
pub async fn serve(config: ServerConfig) -> anyhow::Result<()> {
    let app = App::open(config)?;
    let shutdown = CancellationToken::new();
    let background = tasks::spawn_all(&app, shutdown.clone());

    let listener = tokio::net::TcpListener::bind(app.config.listen)
        .await
        .with_context(|| format!("binding {}", app.config.listen))?;
    tracing::info!(addr = %app.config.listen, version = VERSION, "vp-server listening");

    let token = shutdown.clone();
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            token.cancel();
        })
        .await
        .context("HTTP server")?;

    shutdown.cancel();
    for task in background {
        let _ = task.await;
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    pub fn test_app(dir: &std::path::Path) -> App {
        let config = ServerConfig {
            storage_root: dir.join("data"),
            data_dir: dir.join("config"),
            ..ServerConfig::default()
        };
        App::open(config).unwrap()
    }

    #[tokio::test]
    async fn open_creates_layout_and_database() {
        let dir = tempfile::tempdir().unwrap();
        let app = test_app(dir.path());
        assert!(app.storage.root().join("inbox").is_dir());
        assert!(app.config.database_path().is_file());
    }

    #[tokio::test]
    async fn health_reports_version() {
        let dir = tempfile::tempdir().unwrap();
        let response = router(test_app(dir.path()))
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], "ok");
        assert!(
            json["version"]
                .as_str()
                .unwrap()
                .starts_with(env!("CARGO_PKG_VERSION"))
        );
    }
}
