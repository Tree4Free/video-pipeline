//! HTTP-API des Catalog (OpenAPI: `docs/api/openapi.yaml`, alle Pfade unter `/api/v1`).
//!
//! Neue Bereiche liefern `fn routes() -> Router<AppState>` und werden in [`router`] im
//! geschützten Teil eingehängt; Anmeldung und `401` übernimmt die Middleware.

pub mod actions;
pub mod artists;
pub mod auth;
pub mod commands;
pub mod dashboard;
pub mod duplicates;
pub mod encode;
pub mod error;
pub mod events;
pub mod health;
pub mod logs;
pub mod model;
pub mod paging;
pub mod query;
pub mod recheck;
pub mod rejects;
pub mod rename;
pub mod services;
pub mod settings;
pub mod static_files;
pub mod trash;
pub mod unsorted;
pub mod videos;
pub mod ws;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::middleware::from_fn_with_state;
use axum::routing::{any, get};

use crate::db::Readers;
use crate::db::videos::SharedStuckPolicy;
use crate::thumbnails::ThumbnailService;

#[derive(Clone)]
pub struct AppState {
    pub readers: Arc<Readers>,
    /// Writer for projecting self-published events (artist endpoints).
    pub writer: crate::db::Writer,
    pub auth: Arc<auth::Auth>,
    pub started_at: Instant,
    /// Veröffentlicht Commands auf NATS (ohne Verbindung: `503`).
    pub commands: Arc<dyn commands::CommandPublisher>,
    pub idempotency: Arc<commands::IdempotencyCache>,
    pub thumbnails: Arc<ThumbnailService>,
    /// Regeln für „hängende“ Videos (Design-Doc 10).
    pub stuck_policy: SharedStuckPolicy,
    /// Live-Fortschritt laufender Encodes (Dashboard).
    pub progress: Arc<crate::live::progress::LiveProgress>,
    /// Query `vp.matcher.recheck` („Erneut prüfen“); ohne NATS antwortet der Endpunkt mit `503`.
    pub recheck: Arc<dyn recheck::RecheckClient>,
    /// Service-Instanzen aus Heartbeats.
    pub services: Arc<crate::live::services::ServiceRegistry>,
    /// KV bucket `vp-config` (settings endpoints); without NATS every access is `503`.
    pub config_store: Arc<dyn crate::settings::ConfigStore>,
    /// Sorter naming rules (letter groups, search keys).
    pub naming: crate::naming::SharedNaming,
    /// Newly stored events (projection → WebSocket).
    pub events: crate::live::events::EventBus,
    /// Newly stored log records (log ingest → live channel, #376).
    pub logs: crate::logs::LogBus,
    /// WebSocket timing and limits.
    pub ws: ws::WsConfig,
}

/// Baut den kompletten Router: `/api/v1/*` (Rest-API) und die Web-UI für alle übrigen Pfade.
pub fn router(state: AppState, web_dir: Option<PathBuf>) -> Router {
    // Unbekannte Pfade sind ohne Sitzung ebenfalls `401` (kein Pfad-Orakel), mit Sitzung `404`.
    let protected = Router::new()
        .merge(auth::protected_routes())
        .merge(events::routes())
        .merge(logs::routes())
        .merge(actions::routes())
        .merge(videos::routes())
        .merge(encode::routes())
        .merge(dashboard::routes())
        .merge(duplicates::routes())
        .merge(rejects::routes())
        .merge(rename::routes())
        .merge(services::routes())
        .merge(settings::routes())
        .merge(unsorted::routes())
        .merge(artists::routes())
        .merge(trash::routes())
        .merge(ws::routes())
        .layer(from_fn_with_state(state.clone(), auth::require_session));

    let v1 = Router::new()
        .merge(auth::public_routes())
        .route("/health", get(health::health))
        .merge(protected)
        .with_state(state.clone());

    Router::new()
        .nest("/api/v1", v1)
        // Alles unter `/api/`, was keine Route ist, bekommt Problem-JSON – nie `index.html`.
        .route("/api/{*rest}", any(auth::fallback).with_state(state))
        .fallback_service(static_files::service(web_dir))
}
