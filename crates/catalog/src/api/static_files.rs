//! Auslieferung der gebauten Web-UI (SPA mit Fallback auf `index.html`).

use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use tower_http::services::{ServeDir, ServeFile};

/// Dienst für alle Pfade außerhalb von `/api`.
pub fn service(web_dir: Option<PathBuf>) -> Router {
    match web_dir.filter(|d| d.join("index.html").is_file()) {
        Some(dir) => {
            let index = dir.join("index.html");
            let serve = ServeDir::new(&dir).fallback(ServeFile::new(index));
            Router::new()
                .fallback_service(serve)
                .layer(middleware::from_fn(cache_headers))
        }
        None => Router::new().fallback(ui_missing),
    }
}

async fn ui_missing() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Web UI not built: web/dist/index.html is missing (see crates/catalog/README.md).\n",
    )
        .into_response()
}

/// Gehashte Assets dürfen ewig gecacht werden, `index.html` nie.
async fn cache_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let mut resp = next.run(req).await;
    if resp.status().is_success() {
        let value = if is_immutable_asset(&path) {
            "public, max-age=31536000, immutable"
        } else if is_html_entry(&path) {
            "no-cache"
        } else {
            return resp;
        };
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    resp
}

fn is_immutable_asset(path: &str) -> bool {
    path.starts_with("/_app/immutable/")
}

/// `/`, `/index.html` und SPA-Routen ohne Dateiendung liefern `index.html`.
fn is_html_entry(path: &str) -> bool {
    path.ends_with(".html")
        || Path::new(path)
            .file_name()
            .is_none_or(|n| !n.to_string_lossy().contains('.'))
}
