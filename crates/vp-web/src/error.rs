//! Errors of the web handlers, shown as a small HTML page.

use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};

#[derive(Debug, thiserror::Error)]
pub enum WebError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Internal(String),
}

impl From<vp_catalog::DbError> for WebError {
    fn from(e: vp_catalog::DbError) -> Self {
        match e {
            vp_catalog::DbError::NotFound(m) => WebError::NotFound(m),
            vp_catalog::DbError::Conflict(m) => WebError::BadRequest(m),
            e => WebError::Internal(e.to_string()),
        }
    }
}

impl From<vp_extensions::ExtensionError> for WebError {
    fn from(e: vp_extensions::ExtensionError) -> Self {
        use vp_extensions::ExtensionError as E;
        match e {
            E::NotFound(m) => WebError::NotFound(m),
            E::Invalid(m) => WebError::BadRequest(m),
            E::Db(e) => e.into(),
            e @ E::Io { .. } => WebError::Internal(e.to_string()),
        }
    }
}

impl From<askama::Error> for WebError {
    fn from(e: askama::Error) -> Self {
        WebError::Internal(format!("template: {e}"))
    }
}

macro_rules! bad_request_from {
    ($($t:ty),*) => {$(
        impl From<$t> for WebError {
            fn from(e: $t) -> Self {
                WebError::BadRequest(e.to_string())
            }
        }
    )*};
}
bad_request_from!(
    vp_catalog::files::MoveError,
    vp_analyzer::service::AnalyzeError,
    vp_sorter::service::SortError,
    vp_matcher::service::MatchError,
    serde_json::Error
);

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        let status = match &self {
            WebError::NotFound(_) => StatusCode::NOT_FOUND,
            WebError::BadRequest(_) => StatusCode::BAD_REQUEST,
            WebError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            tracing::error!(error = %self, "web request failed");
        }
        let msg = html_escape(&self.to_string());
        let body = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Error</title>\
             <link rel=\"stylesheet\" href=\"/static/app.css\"></head>\
             <body class=\"bg-slate-50 p-8 font-sans\"><div class=\"max-w-xl mx-auto rounded-lg \
             border border-red-200 bg-red-50 p-6\"><h1 class=\"text-lg font-semibold text-red-800\">\
             {}</h1><p class=\"mt-2 text-red-700\">{msg}</p><p class=\"mt-4\">\
             <a class=\"text-blue-700 underline\" href=\"javascript:history.back()\">Back</a>\
             </p></div></body></html>",
            status.canonical_reason().unwrap_or("Error")
        );
        (status, Html(body)).into_response()
    }
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
