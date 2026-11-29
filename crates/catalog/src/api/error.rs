//! Fehlerantworten als `application/problem+json` (RFC 9457).

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::db::DbError;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("upgrade required")]
    UpgradeRequired,
    #[error("not found")]
    NotFound,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("not implemented: {0}")]
    NotImplemented(String),
    #[error("commands unavailable: {0}")]
    CommandsUnavailable(String),
    #[error("not found: {0}")]
    NotFoundDetail(String),
    #[error("service unavailable, retry in {retry_after_s}s")]
    Unavailable { retry_after_s: u64 },
    #[error("too many requests, retry in {retry_after_s}s")]
    TooManyRequests { retry_after_s: u64 },
    #[error("precondition failed: {0}")]
    PreconditionFailed(String),
    /// Validation errors as `errors: [{pointer, message}]` (422).
    #[error("unprocessable: {0}")]
    Unprocessable(String, Vec<(String, String)>),
    #[error("gateway timeout: {0}")]
    GatewayTimeout(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<DbError> for ApiError {
    fn from(e: DbError) -> Self {
        ApiError::Internal(e.to_string())
    }
}

impl ApiError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        ApiError::BadRequest(msg.into())
    }

    fn parts(&self) -> (StatusCode, &'static str, String) {
        match self {
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, "Bad Request", m.clone()),
            ApiError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "Unauthorized",
                "login required or credentials invalid".into(),
            ),
            ApiError::Forbidden(m) => (StatusCode::FORBIDDEN, "Forbidden", m.clone()),
            ApiError::UpgradeRequired => (
                StatusCode::UPGRADE_REQUIRED,
                "Upgrade Required",
                "this endpoint requires a WebSocket upgrade".into(),
            ),
            ApiError::NotFound => (
                StatusCode::NOT_FOUND,
                "Not Found",
                "no such resource".into(),
            ),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, "Conflict", m.clone()),
            ApiError::NotImplemented(m) => {
                (StatusCode::NOT_IMPLEMENTED, "Not Implemented", m.clone())
            }
            ApiError::CommandsUnavailable(m) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Service Unavailable",
                m.clone(),
            ),
            ApiError::NotFoundDetail(m) => (StatusCode::NOT_FOUND, "Not Found", m.clone()),
            ApiError::Unavailable { retry_after_s } => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Service Unavailable",
                format!("temporarily unavailable, retry in {retry_after_s} s"),
            ),
            ApiError::TooManyRequests { retry_after_s } => (
                StatusCode::TOO_MANY_REQUESTS,
                "Too Many Requests",
                format!("too many failed login attempts, retry in {retry_after_s} s"),
            ),
            ApiError::PreconditionFailed(m) => (
                StatusCode::PRECONDITION_FAILED,
                "Precondition Failed",
                m.clone(),
            ),
            ApiError::Unprocessable(m, _) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "Unprocessable Entity",
                m.clone(),
            ),
            ApiError::GatewayTimeout(m) => {
                (StatusCode::GATEWAY_TIMEOUT, "Gateway Timeout", m.clone())
            }
            // Interne Details gehören ins Log, nicht in die Antwort.
            ApiError::Internal(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "internal error".into(),
            ),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let ApiError::Internal(msg) = &self {
            tracing::error!(error = %msg, "internal API error");
        }
        let (status, title, detail) = self.parts();
        let mut body = json!({
            "type": "about:blank",
            "title": title,
            "status": status.as_u16(),
            "detail": detail,
        });
        if let ApiError::Unprocessable(_, errors) = &self {
            body["errors"] = errors
                .iter()
                .map(|(pointer, message)| json!({ "pointer": pointer, "message": message }))
                .collect();
        }
        let mut resp = (status, Json(body)).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if let ApiError::TooManyRequests { retry_after_s }
        | ApiError::Unavailable { retry_after_s } = self
        {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_s));
        }
        resp
    }
}

/// Fallback für unbekannte Pfade unter `/api/`.
pub async fn not_found() -> ApiError {
    ApiError::NotFound
}
