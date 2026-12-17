//! Static files, embedded into the binary.

use axum::extract::Path;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

const APP_CSS: &[u8] = include_bytes!("../assets/app.css");
const HTMX: &[u8] = include_bytes!("../assets/htmx.min.js");
const HTMX_SSE: &[u8] = include_bytes!("../assets/htmx-sse.min.js");
const ICON_SVG: &[u8] = include_bytes!("../assets/icon.svg");
const APPLE_TOUCH_ICON: &[u8] = include_bytes!("../assets/apple-touch-icon.png");
const FAVICON: &[u8] = include_bytes!("../assets/favicon.ico");

pub async fn serve(Path(file): Path<String>) -> Response {
    let (body, mime) = match file.as_str() {
        "app.css" => (APP_CSS, "text/css; charset=utf-8"),
        "htmx.min.js" => (HTMX, "text/javascript; charset=utf-8"),
        "htmx-sse.min.js" => (HTMX_SSE, "text/javascript; charset=utf-8"),
        "icon.svg" => (ICON_SVG, "image/svg+xml"),
        "apple-touch-icon.png" => (APPLE_TOUCH_ICON, "image/png"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    cached(body, mime)
}

/// `/favicon.ico`, which browsers ask for without a link in the page.
pub async fn favicon() -> Response {
    cached(FAVICON, "image/x-icon")
}

fn cached(body: &'static [u8], mime: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}
