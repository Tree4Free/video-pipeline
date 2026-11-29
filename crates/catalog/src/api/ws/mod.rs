//! `GET /api/v1/ws`: live stream of events, heartbeats and progress (`docs/api/websocket.md`,
//! Design-Doc 4.3, 9).

mod filter;
mod protocol;
mod session;

use std::time::Duration;

use axum::Router;
use axum::routing::get;

use super::AppState;

pub use filter::Filter;
pub use protocol::{ClientMessage, parse_client_message};

/// Close code: session expired.
pub const CLOSE_SESSION_EXPIRED: u16 = 4401;
/// Close code: client too slow.
pub const CLOSE_SLOW_CONSUMER: u16 = 4408;

/// Timing and limits of a connection; tests use shorter values.
#[derive(Debug, Clone)]
pub struct WsConfig {
    /// Interval of WebSocket ping frames.
    pub ping_interval: Duration,
    /// Silence from the client after which the connection is closed.
    pub pong_timeout: Duration,
    /// Minimum spacing of `progress` messages per video and subscription.
    pub progress_interval: Duration,
    /// How often the session is re-checked.
    pub session_check_interval: Duration,
    /// Maximum number of events sent for one `since` replay.
    pub replay_limit: usize,
    /// A single send that takes longer marks the client as slow.
    pub send_timeout: Duration,
    /// Maximum number of subscriptions per connection.
    pub max_subscriptions: usize,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(30),
            pong_timeout: Duration::from_secs(60),
            progress_interval: Duration::from_secs(1),
            session_check_interval: Duration::from_secs(1),
            replay_limit: 1000,
            send_timeout: Duration::from_secs(10),
            max_subscriptions: 32,
        }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/ws", get(session::upgrade))
}
