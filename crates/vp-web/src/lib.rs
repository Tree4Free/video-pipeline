//! Web UI: server-rendered pages (askama) with htmx for partial updates and live events,
//! styled with Tailwind (the CSS is built by `tools/build-css.sh` and embedded).
//!
//! Every change is a plain HTML form that posts and redirects back (POST/redirect/GET); htmx
//! boosts the links and forms so pages switch without a full reload.
//!
//! The UI has no login: run it in a trusted network or behind a reverse proxy that
//! authenticates. Changes from other sites are refused (see [`same_origin`]).

mod assets;
mod error;
mod events;
mod forms;
mod pages;
mod present;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use vp_analyzer::Analyzer;
use vp_catalog::Db;
use vp_core::events::EventBus;
use vp_core::paths::StorageRoot;
use vp_extensions::Extensions;
use vp_hasher::Hasher;
use vp_hasher::api::ApiState;
use vp_matcher::MatchService;
use vp_sorter::Sorter;

pub use error::WebError;

/// What the pages need from the running server.
#[derive(Clone)]
pub struct WebState {
    pub db: Db,
    pub bus: EventBus,
    pub storage: StorageRoot,
    pub hasher: Hasher,
    pub worker_api: ApiState,
    pub matcher: Arc<MatchService>,
    pub analyzer: Arc<Analyzer>,
    pub sorter: Arc<Sorter>,
    pub extensions: Extensions,
    /// Extensions can be created and edited in the browser.
    pub extension_editor: bool,
    /// Version shown in the footer.
    pub version: &'static str,
}

impl std::fmt::Debug for WebState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebState").finish_non_exhaustive()
    }
}

/// Routes of the web UI.
pub fn router(state: WebState) -> Router {
    Router::new()
        .route("/", get(pages::dashboard::page))
        .route("/events/stream", get(events::stream))
        .route("/videos", get(pages::videos::list))
        .route("/videos/{id}", get(pages::videos::detail))
        .route("/videos/{id}/file", get(pages::videos::file))
        .route("/videos/{id}/player", get(pages::duplicates::player))
        .route("/videos/{id}/assign", post(pages::videos::assign))
        .route("/videos/{id}/trash", post(pages::videos::trash))
        .route("/compare", get(pages::compare::page))
        .route("/duplicates", get(pages::duplicates::list))
        .route(
            "/duplicates/identical/keep-library",
            post(pages::duplicates::keep_library_for_identical),
        )
        .route("/duplicates/{id}/resolve", post(pages::duplicates::resolve))
        .route("/unsorted", get(pages::videos::unsorted))
        .route(
            "/artists",
            get(pages::artists::list).post(pages::artists::add),
        )
        .route(
            "/artists/suggestions/accept",
            post(pages::artists::accept_suggestion),
        )
        .route(
            "/artists/suggestions/reject",
            post(pages::artists::reject_suggestion),
        )
        .route("/artists/merge", post(pages::artists::merge_many))
        .route("/artists/{id}", get(pages::artists::detail))
        .route("/artists/{id}/rename", post(pages::artists::rename))
        .route("/artists/{id}/aliases", post(pages::artists::add_alias))
        .route(
            "/artists/{id}/aliases/remove",
            post(pages::artists::remove_alias),
        )
        .route("/artists/{id}/merge", post(pages::artists::merge))
        .route("/artists/{id}/delete", post(pages::artists::delete))
        .route("/rejects", get(pages::rejects::list))
        .route("/rejects/{id}/retry", post(pages::rejects::retry))
        .route("/rejects/{id}/trash", post(pages::rejects::trash))
        .route("/trash", get(pages::trash::list))
        .route("/trash/purge", post(pages::trash::purge))
        .route(
            "/workers",
            get(pages::workers::list).post(pages::workers::add),
        )
        .route("/workers/{id}", post(pages::workers::update))
        .route("/workers/{id}/token", post(pages::workers::token))
        .route("/workers/{id}/remove", post(pages::workers::remove))
        .route(
            "/extensions",
            get(pages::extensions::list).post(pages::extensions::create),
        )
        .route("/extensions/{id}", get(pages::extensions::detail))
        .route("/extensions/{id}/enabled", post(pages::extensions::enable))
        .route("/extensions/{id}/config", post(pages::extensions::config))
        .route("/extensions/{id}/delete", post(pages::extensions::delete))
        .route("/extensions/{id}/forget", post(pages::extensions::forget))
        .route(
            "/extensions/{id}/files",
            get(pages::extensions::file).post(pages::extensions::save_file),
        )
        .route(
            "/extensions/{id}/actions/{action}",
            post(pages::extensions::global_action),
        )
        .route(
            "/extensions/{id}/timers/{timer}",
            post(pages::extensions::timer),
        )
        .route("/extension-runs/{id}", get(pages::extensions::run))
        .route(
            "/extension-runs/{id}/cancel",
            post(pages::extensions::cancel),
        )
        .route(
            "/videos/{id}/extensions/{extension}/data",
            post(pages::extensions::video_data),
        )
        .route(
            "/videos/{id}/extensions/{extension}/actions/{action}",
            post(pages::extensions::video_action),
        )
        .route(
            "/artists/{id}/extensions/{extension}/data",
            post(pages::extensions::artist_data),
        )
        .route(
            "/artists/{id}/extensions/{extension}/actions/{action}",
            post(pages::extensions::artist_action),
        )
        .route("/settings", get(pages::settings::page))
        .route(
            "/settings/import",
            get(pages::import::status).post(pages::import::start),
        )
        .route("/settings/{key}", post(pages::settings::save))
        .route("/static/{file}", get(assets::serve))
        .route("/favicon.ico", get(assets::favicon))
        .layer(axum::Extension(pages::import::ImportRunner::default()))
        .layer(middleware::from_fn(same_origin))
        .layer(middleware::from_fn(log_slow))
        .with_state(state)
}

/// Responses that take longer than this are logged as warnings.
const SLOW_REQUEST: Duration = Duration::from_millis(500);

/// Logs how long the server took until the response headers, as a warning when it was slow,
/// so slow pages show up in the log with their path. Streamed bodies (video files, live
/// events) are not included.
async fn log_slow(request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let elapsed = started.elapsed();
    let ms = elapsed.as_millis() as u64;
    let status = response.status().as_u16();
    if elapsed >= SLOW_REQUEST {
        tracing::warn!(%method, path, status, ms, "slow web request");
    } else {
        tracing::debug!(%method, path, status, ms, "web request");
    }
    response
}

/// Refuses state-changing requests that a browser sends from another site (cross-site request
/// forgery): when `Origin` (or else `Referer`) is present, its host must equal `Host` (or
/// `X-Forwarded-Host`).
/// Requests without both headers come from non-browser clients and pass.
pub async fn same_origin(request: Request, next: Next) -> Response {
    if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        return next.run(request).await;
    }
    let headers = request.headers();
    let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let source = text(header::ORIGIN)
        .filter(|o| *o != "null")
        .or_else(|| text(header::REFERER));
    if let Some(source) = source {
        let source_host = source
            .split_once("://")
            .map(|(_, rest)| rest.split('/').next().unwrap_or_default());
        // Behind a reverse proxy that rewrites `Host`, the original host is in
        // `X-Forwarded-Host`.
        let allowed = [
            text(header::HOST),
            text(header::HeaderName::from_static("x-forwarded-host")),
        ];
        if source_host.is_none() || !allowed.iter().any(|h| h.is_some() && *h == source_host) {
            tracing::warn!(source, "cross-site request refused");
            return (StatusCode::FORBIDDEN, "cross-site request refused").into_response();
        }
    } else if text(header::ORIGIN) == Some("null") {
        return (StatusCode::FORBIDDEN, "cross-site request refused").into_response();
    }
    next.run(request).await
}
