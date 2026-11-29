//! Anmeldung: ein lokaler Benutzer, argon2-Passwort, Sitzungen im Speicher,
//! Rate-Limit für Fehlversuche je Client-IP.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordVerifier};
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::AppState;
use super::error::ApiError;

pub const COOKIE_NAME: &str = "vp_session";
/// Fehlversuche je Client-IP, nach denen gesperrt wird.
pub const MAX_FAILURES: usize = 5;
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);

/// Injizierbare Uhr (Tests).
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

pub struct AuthConfig {
    pub user: String,
    pub password_hash: String,
    pub ttl: Duration,
    pub secure_cookie: bool,
}

/// Angemeldete Sitzung; wird von der Middleware als Request-Extension bereitgestellt.
#[derive(Debug, Clone)]
pub struct Session {
    pub username: String,
    pub expires_at: SystemTime,
}

/// Der Cookie-Token der aktuellen Anfrage (Request-Extension, für Logout).
#[derive(Debug, Clone)]
pub struct SessionToken(pub String);

pub struct Auth {
    cfg: AuthConfig,
    clock: Clock,
    sessions: Mutex<HashMap<String, Session>>,
    failures: Mutex<HashMap<IpAddr, VecDeque<SystemTime>>>,
}

fn token_key(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

impl Auth {
    pub fn new(cfg: AuthConfig, clock: Clock) -> Self {
        Self {
            cfg,
            clock,
            sessions: Mutex::default(),
            failures: Mutex::default(),
        }
    }

    fn now(&self) -> SystemTime {
        (self.clock)()
    }

    /// Reserviert atomar einen Versuch für `ip` (Prüfen und Zählen unter einem Lock), damit
    /// gleichzeitige Anfragen das Limit nicht umgehen. Ist die IP gesperrt, liefert es die
    /// Sekunden bis zum nächsten erlaubten Versuch. Veraltete Einträge aller IPs werden entfernt.
    fn try_begin_attempt(&self, ip: IpAddr) -> Result<(), u64> {
        let now = self.now();
        let mut map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, q| {
            while q
                .front()
                .is_some_and(|t| now.duration_since(*t).unwrap_or_default() >= FAILURE_WINDOW)
            {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = map.entry(ip).or_default();
        if q.len() >= MAX_FAILURES {
            let elapsed = now
                .duration_since(q.front().copied().unwrap_or(now))
                .unwrap_or_default();
            return Err((FAILURE_WINDOW - elapsed).as_secs_f64().ceil().max(1.0) as u64);
        }
        q.push_back(now);
        Ok(())
    }

    fn clear_failures(&self, ip: IpAddr) {
        self.failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&ip);
    }

    /// Prüft die Zugangsdaten; Erfolg liefert den Klartext-Token und die Sitzung.
    pub async fn login(
        self: &Arc<Self>,
        ip: IpAddr,
        username: &str,
        password: &str,
    ) -> Result<(String, Session), ApiError> {
        self.try_begin_attempt(ip)
            .map_err(|retry_after_s| ApiError::TooManyRequests { retry_after_s })?;
        let this = Arc::clone(self);
        let (user, pw) = (username.to_owned(), password.to_owned());
        // Das Passwort wird immer geprüft, damit falscher Benutzer und falsches Passwort
        // gleich lange dauern und gleich antworten.
        let ok = tokio::task::spawn_blocking(move || {
            let hash_ok = PasswordHash::new(&this.cfg.password_hash)
                .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
                .unwrap_or(false);
            hash_ok && user == this.cfg.user
        })
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        if !ok {
            // Der Versuch ist schon reserviert und zählt damit als Fehlversuch.
            return Err(ApiError::Unauthorized);
        }
        self.clear_failures(ip);
        let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let session = Session {
            username: self.cfg.user.clone(),
            expires_at: self.now() + self.cfg.ttl,
        };
        let now = self.now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|_, s| s.expires_at > now);
        sessions.insert(token_key(&token), session.clone());
        Ok((token, session))
    }

    /// Sucht die Sitzung und verlängert sie (gleitend).
    pub fn touch(&self, token: &str) -> Option<Session> {
        let now = self.now();
        let key = token_key(token);
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let s = sessions.get_mut(&key)?;
        if s.expires_at <= now {
            sessions.remove(&key);
            return None;
        }
        s.expires_at = now + self.cfg.ttl;
        Some(s.clone())
    }

    /// Looks up a session without extending it (long-lived WebSocket connections must not
    /// keep the session alive on their own).
    pub fn peek(&self, token: &str) -> Option<Session> {
        let now = self.now();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&token_key(token))
            .filter(|s| s.expires_at > now)
            .cloned()
    }

    pub fn logout(&self, token: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token_key(token));
    }

    pub fn set_cookie(&self, token: &str, max_age_s: u64) -> HeaderValue {
        let secure = if self.cfg.secure_cookie {
            "; Secure"
        } else {
            ""
        };
        HeaderValue::from_str(&format!(
            "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age_s}{secure}"
        ))
        .expect("cookie is ASCII")
    }

    pub fn ttl_secs(&self) -> u64 {
        self.cfg.ttl.as_secs()
    }
}

fn session_info(s: &Session) -> Value {
    json!({
        "username": s.username,
        "expires_at": DateTime::<Utc>::from(s.expires_at).to_rfc3339_opts(SecondsFormat::Millis, true),
    })
}

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE_NAME)
        .map(|(_, v)| v.to_owned())
        .filter(|v| !v.is_empty())
}

/// Client-IP aus `ConnectInfo`; fehlt sie (Tests ohne Socket), gilt `0.0.0.0`.
struct ClientIp(IpAddr);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        Ok(Self(ip))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    username: String,
    password: String,
}

async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("application/json")
        });
    if !is_json {
        return Err(ApiError::bad_request(
            "content type must be application/json",
        ));
    }
    let req: LoginRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("invalid login request: {e}")))?;
    if req.username.is_empty() || req.password.is_empty() {
        return Err(ApiError::bad_request(
            "username and password must not be empty",
        ));
    }
    let (token, session) = state.auth.login(ip, &req.username, &req.password).await?;
    let mut resp = Json(session_info(&session)).into_response();
    resp.headers_mut().append(
        header::SET_COOKIE,
        state.auth.set_cookie(&token, state.auth.ttl_secs()),
    );
    Ok(resp)
}

async fn logout(
    State(state): State<AppState>,
    axum::Extension(SessionToken(token)): axum::Extension<SessionToken>,
) -> Response {
    state.auth.logout(&token);
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, state.auth.set_cookie("", 0));
    resp
}

async fn session(axum::Extension(s): axum::Extension<Session>) -> Json<Value> {
    Json(session_info(&s))
}

/// Öffentliche Auth-Routen.
pub fn public_routes() -> Router<AppState> {
    Router::new().route("/auth/login", post(login))
}

/// Auth-Routen, die eine Sitzung brauchen.
pub fn protected_routes() -> Router<AppState> {
    Router::new()
        .route("/auth/logout", post(logout))
        .route("/auth/session", get(session))
}

/// Fallback für unbekannte Pfade unter `/api/v1`: ohne Sitzung `401` (kein Pfad-Orakel,
/// auch für noch nicht implementierte Routen), mit Sitzung `404`.
pub async fn fallback(State(state): State<AppState>, headers: HeaderMap) -> ApiError {
    match cookie_token(&headers).and_then(|t| state.auth.touch(&t)) {
        Some(_) => ApiError::NotFound,
        None => ApiError::Unauthorized,
    }
}

/// Middleware: Sitzung aus dem Cookie prüfen und verlängern, sonst `401`.
pub async fn require_session(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(token) = cookie_token(req.headers()) else {
        return ApiError::Unauthorized.into_response();
    };
    let Some(session) = state.auth.touch(&token) else {
        return ApiError::Unauthorized.into_response();
    };
    req.extensions_mut().insert(session);
    req.extensions_mut().insert(SessionToken(token.clone()));
    let mut resp = next.run(req).await;
    // Cookie mitverlängern, damit die Sitzung auch im Browser gleitend bleibt.
    if !resp.headers().contains_key(header::SET_COOKIE) {
        resp.headers_mut().append(
            header::SET_COOKIE,
            state.auth.set_cookie(&token, state.auth.ttl_secs()),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_is_found_among_others() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; vp_session=tok; b=2".parse().unwrap());
        assert_eq!(cookie_token(&h).as_deref(), Some("tok"));
        h.insert(header::COOKIE, "vp_session=".parse().unwrap());
        assert_eq!(cookie_token(&h), None);
    }
}
