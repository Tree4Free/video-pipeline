//! One WebSocket connection: upgrade checks, subscriptions and delivery.

use std::collections::{HashMap, HashSet};
use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use chrono::SecondsFormat;
use rusqlite::Connection;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout};

use super::filter::PROGRESS_EVENT_TYPE;
use super::protocol::{
    API_VERSION, Channel, ClientMessage, ServerMessage, Subscribe, parse_client_message,
};
use super::{CLOSE_SESSION_EXPIRED, CLOSE_SLOW_CONSUMER, Filter, WsConfig};
use crate::api::AppState;
use crate::api::auth::{Session, SessionToken};
use crate::api::error::ApiError;
use crate::db::logs::StoredLog;
use crate::db::{DbError, events, videos};
use crate::live::events::{StoredEvent, VideoShort};
use crate::live::services::ServiceChange;
use crate::progress::EncodeProgress;
use crate::projection::envelope_from;

const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Rows fetched per query while scanning for replay matches.
const REPLAY_BATCH: usize = 500;

/// Same-origin check against `Host` (Cross-Site WebSocket Hijacking). Requests without
/// `Origin` (not sent by browsers) are allowed.
fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let (Ok(origin), Some(Ok(host))) = (
        origin.to_str(),
        headers.get(header::HOST).map(|h| h.to_str()),
    ) else {
        return false;
    };
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or_default();
    !authority.is_empty() && authority.eq_ignore_ascii_case(host)
}

/// Session check happened in the middleware (`401`); this handles `Origin` (`403`) and the
/// upgrade itself (`426` when the request is no WebSocket handshake).
pub async fn upgrade(
    State(state): State<AppState>,
    Extension(_session): Extension<Session>,
    Extension(SessionToken(token)): Extension<SessionToken>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, Response> {
    if !origin_allowed(&headers) {
        tracing::warn!("websocket upgrade rejected: foreign origin");
        return Err(ApiError::Forbidden("origin not allowed".into()).into_response());
    }
    let ws = ws.map_err(|_| {
        let mut r = ApiError::UpgradeRequired.into_response();
        r.headers_mut().insert(
            header::UPGRADE,
            axum::http::HeaderValue::from_static("websocket"),
        );
        r
    })?;
    Ok(ws
        .max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| run(socket, state, token))
        .into_response())
}

/// Why a connection ends.
enum Exit {
    /// Close with this code (best effort).
    Close(u16, &'static str),
    /// The peer is gone or the socket failed.
    Gone,
}

struct Sub {
    channels: HashSet<Channel>,
    filter: Filter,
    /// Events already sent by the `since` replay; a live copy is skipped.
    replayed: HashSet<String>,
    /// Progress throttling per video.
    throttle: HashMap<i64, Throttle>,
}

#[derive(Default)]
struct Throttle {
    last_sent: Option<Instant>,
    pending: Option<EncodeProgress>,
}

struct Conn {
    socket: WebSocket,
    state: AppState,
    cfg: WsConfig,
    subs: HashMap<String, Sub>,
    /// `videos.id` → correlation ID, for the `correlation_ids` filter on progress.
    correlations: HashMap<i64, Option<String>>,
}

async fn run(socket: WebSocket, state: AppState, token: String) {
    let cfg = state.ws.clone();
    let mut bus = state.events.subscribe();
    let mut heartbeats = state.services.subscribe();
    let mut progress = state.progress.subscribe();
    let mut conn = Conn {
        socket,
        cfg: cfg.clone(),
        state,
        subs: HashMap::new(),
        correlations: HashMap::new(),
    };
    // Created on the first `logs` subscription, so idle dashboards are not woken per record.
    let mut logs: Option<Recv<Arc<StoredLog>>> = None;
    let exit = conn
        .serve(&token, &mut bus, &mut heartbeats, &mut progress, &mut logs)
        .await;
    if let Err(Exit::Close(code, reason)) = exit {
        let _ = timeout(
            Duration::from_secs(1),
            conn.socket.send(Message::Close(Some(CloseFrame {
                code,
                reason: reason.into(),
            }))),
        )
        .await;
    }
}

type Recv<T> = tokio::sync::broadcast::Receiver<T>;

fn lagged(r: Result<Arc<StoredEvent>, RecvError>) -> Result<Option<Arc<StoredEvent>>, Exit> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(RecvError::Lagged(n)) => {
            tracing::warn!(skipped = n, "websocket client too slow");
            Err(Exit::Close(CLOSE_SLOW_CONSUMER, "slow consumer"))
        }
        Err(RecvError::Closed) => Err(Exit::Close(1001, "server shutting down")),
    }
}

fn lagged_any<T>(r: Result<T, RecvError>) -> Result<T, Exit> {
    match r {
        Ok(v) => Ok(v),
        Err(RecvError::Lagged(n)) => {
            tracing::warn!(skipped = n, "websocket client too slow");
            Err(Exit::Close(CLOSE_SLOW_CONSUMER, "slow consumer"))
        }
        Err(RecvError::Closed) => Err(Exit::Close(1001, "server shutting down")),
    }
}

impl Conn {
    async fn serve(
        &mut self,
        token: &str,
        bus: &mut Recv<Arc<StoredEvent>>,
        heartbeats: &mut Recv<ServiceChange>,
        progress: &mut Recv<EncodeProgress>,
        logs: &mut Option<Recv<Arc<StoredLog>>>,
    ) -> Result<(), Exit> {
        let last = self
            .state
            .readers
            .read(events::last_id)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "websocket hello failed");
                Exit::Close(1011, "internal error")
            })?;
        self.send(ServerMessage::Hello {
            server_time: chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            api_version: API_VERSION,
            last_event_id: last,
        })
        .await?;

        let mut ping = interval(self.cfg.ping_interval);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ping.tick().await;
        let mut check = interval(self.cfg.session_check_interval);
        check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last_seen = Instant::now();

        loop {
            let flush_at = self.next_flush();
            tokio::select! {
                frame = self.socket.recv() => {
                    let Some(Ok(frame)) = frame else { return Err(Exit::Gone) };
                    last_seen = Instant::now();
                    match frame {
                        Message::Text(t) => self.on_text(t.as_str(), logs).await?,
                        Message::Binary(_) => self.send_error("invalid_message", "binary frames are not supported", None).await?,
                        Message::Close(_) => return Err(Exit::Gone),
                        Message::Ping(_) | Message::Pong(_) => {}
                    }
                }
                r = bus.recv() => {
                    if let Some(ev) = lagged(r)? {
                        self.deliver_event(&ev).await?;
                    }
                }
                r = heartbeats.recv() => {
                    let change = lagged_any(r)?;
                    self.deliver_heartbeat(change).await?;
                }
                r = progress.recv() => {
                    let p = lagged_any(r)?;
                    self.deliver_progress(p).await?;
                }
                r = async {
                    match logs.as_mut() {
                        Some(r) => r.recv().await,
                        None => pending().await,
                    }
                } => match r {
                    Ok(log) => self.deliver_log(&log).await?,
                    Err(RecvError::Lagged(n)) => self.deliver_logs_dropped(n).await?,
                    Err(RecvError::Closed) => *logs = None,
                },
                () = async {
                    match flush_at {
                        Some(t) => sleep_until(t).await,
                        None => pending().await,
                    }
                } => self.flush_progress().await?,
                _ = ping.tick() => {
                    if last_seen.elapsed() > self.cfg.pong_timeout {
                        tracing::debug!("websocket ping timeout");
                        return Err(Exit::Close(1001, "ping timeout"));
                    }
                    self.raw(Message::Ping(Vec::new().into())).await?;
                }
                _ = check.tick() => {
                    if self.state.auth.peek(token).is_none() {
                        self.send_error("session_expired", "session expired", None).await?;
                        return Err(Exit::Close(CLOSE_SESSION_EXPIRED, "session expired"));
                    }
                }
            }
        }
    }

    async fn raw(&mut self, m: Message) -> Result<(), Exit> {
        match timeout(self.cfg.send_timeout, self.socket.send(m)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(Exit::Gone),
            Err(_) => {
                tracing::warn!("websocket send timed out");
                Err(Exit::Close(CLOSE_SLOW_CONSUMER, "slow consumer"))
            }
        }
    }

    async fn send(&mut self, m: ServerMessage) -> Result<(), Exit> {
        let text = serde_json::to_string(&m).map_err(|e| {
            tracing::error!(error = %e, "websocket message not serializable");
            Exit::Close(1011, "internal error")
        })?;
        self.raw(Message::Text(text.into())).await
    }

    async fn send_error(
        &mut self,
        code: &'static str,
        message: &str,
        reference: Option<String>,
    ) -> Result<(), Exit> {
        self.send(ServerMessage::Error {
            code,
            message: message.to_owned(),
            reference,
        })
        .await
    }

    async fn on_text(
        &mut self,
        text: &str,
        logs: &mut Option<Recv<Arc<StoredLog>>>,
    ) -> Result<(), Exit> {
        match parse_client_message(text) {
            Err(r) => self.send_error(r.code, &r.message, r.reference).await,
            Ok(ClientMessage::Ping { nonce }) => self.send(ServerMessage::Pong { nonce }).await,
            Ok(ClientMessage::Unsubscribe { id }) => {
                self.subs.remove(&id);
                self.release_logs(logs);
                Ok(())
            }
            Ok(ClientMessage::Subscribe(s)) => {
                let r = self.subscribe(*s, logs).await;
                self.release_logs(logs);
                r
            }
        }
    }

    /// Drops the log receiver once no subscription wants `logs` any more.
    fn release_logs(&self, logs: &mut Option<Recv<Arc<StoredLog>>>) {
        if logs.is_some()
            && !self
                .subs
                .values()
                .any(|s| s.channels.contains(&Channel::Logs))
        {
            *logs = None;
        }
    }

    async fn subscribe(
        &mut self,
        s: Subscribe,
        logs: &mut Option<Recv<Arc<StoredLog>>>,
    ) -> Result<(), Exit> {
        if !self.subs.contains_key(&s.id) && self.subs.len() >= self.cfg.max_subscriptions {
            return self
                .send_error(
                    "invalid_filter",
                    "too many subscriptions on this connection",
                    Some(s.id),
                )
                .await;
        }
        // Before `subscribed`, so that nothing published after the confirmation is missed.
        if s.channels.contains(&Channel::Logs) {
            logs.get_or_insert_with(|| self.state.logs.subscribe());
        }
        self.send(ServerMessage::Subscribed {
            id: s.id.clone(),
            channels: s.channels.iter().map(|c| c.as_str()).collect(),
        })
        .await?;
        // A replaced subscription starts afresh; until the replay is done the old one is gone.
        self.subs.remove(&s.id);
        let mut replayed = HashSet::new();
        if let (Some(since), true) = (s.since.clone(), s.channels.contains(&Channel::Events)) {
            replayed = self.replay(&s.id, &since, &s.filter).await?;
        }
        self.subs.insert(
            s.id,
            Sub {
                channels: s.channels.into_iter().collect(),
                filter: s.filter,
                replayed,
                throttle: HashMap::new(),
            },
        );
        Ok(())
    }

    /// Sends the persisted events after `since` that match `filter` (`replay: true`).
    /// Returns the IDs sent, so that live copies of them are skipped.
    async fn replay(
        &mut self,
        sub_id: &str,
        since: &str,
        filter: &Filter,
    ) -> Result<HashSet<String>, Exit> {
        let (since_owned, flt, limit) = (since.to_owned(), filter.clone(), self.cfg.replay_limit);
        let (items, truncated) = self
            .state
            .readers
            .read(move |c| collect_replay(c, &since_owned, &flt, limit))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "websocket replay failed");
                Exit::Close(1011, "internal error")
            })?;
        let mut sent = HashSet::new();
        for ev in items {
            sent.insert(ev.envelope.id.to_string());
            self.send_event(sub_id, &ev, true).await?;
        }
        if truncated {
            self.send_error(
                "replay_truncated",
                "too many events since the given ID; load the rest via GET /events",
                Some(sub_id.to_owned()),
            )
            .await?;
        }
        Ok(sent)
    }

    async fn send_event(&mut self, sub: &str, ev: &StoredEvent, replay: bool) -> Result<(), Exit> {
        let event = serde_json::to_value(&ev.envelope).map_err(|e| {
            tracing::error!(error = %e, "event not serializable");
            Exit::Close(1011, "internal error")
        })?;
        self.send(ServerMessage::Event {
            subscription: sub.to_owned(),
            replay,
            event,
            video: ev.video.clone(),
        })
        .await
    }

    async fn deliver_event(&mut self, ev: &StoredEvent) -> Result<(), Exit> {
        let id = ev.envelope.id.to_string();
        let mut targets = Vec::new();
        for (sub_id, sub) in &mut self.subs {
            if !sub.channels.contains(&Channel::Events) || !sub.filter.matches_event(ev) {
                continue;
            }
            // Already sent by the replay of this subscription.
            if sub.replayed.remove(&id) {
                continue;
            }
            targets.push(sub_id.clone());
        }
        for sub_id in targets {
            self.send_event(&sub_id, ev, false).await?;
        }
        Ok(())
    }

    async fn deliver_heartbeat(&mut self, change: ServiceChange) -> Result<(), Exit> {
        let instance = match change {
            ServiceChange::Updated(i) => *i,
            // Status computed by the registry at this moment: `offline`.
            ServiceChange::WentOffline(name) => match self.state.services.get(&name) {
                Some(i) => i,
                None => return Ok(()),
            },
        };
        let targets: Vec<String> = self
            .subs
            .iter()
            .filter(|(_, s)| {
                s.channels.contains(&Channel::Heartbeats) && s.filter.matches_heartbeat(&instance)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for sub in targets {
            self.send(ServerMessage::Heartbeat {
                subscription: sub,
                instance: instance.clone(),
            })
            .await?;
        }
        Ok(())
    }

    /// Sends a stored log record to every `logs` subscription whose filter matches.
    /// Nothing above `debug` is logged on this path: the catalog's own logs come back through
    /// the log bus.
    async fn deliver_log(&mut self, log: &Arc<StoredLog>) -> Result<(), Exit> {
        let targets: Vec<String> = self
            .subs
            .iter()
            .filter(|(_, s)| s.channels.contains(&Channel::Logs) && s.filter.matches_log(log))
            .map(|(id, _)| id.clone())
            .collect();
        for sub in targets {
            self.send(ServerMessage::Log {
                subscription: sub,
                log: StoredLog::clone(log),
            })
            .await?;
        }
        Ok(())
    }

    /// The session fell behind on the log bus by `skipped` records (an upper bound of what a
    /// subscription lost, since the filters cannot be applied to records that are gone).
    async fn deliver_logs_dropped(&mut self, skipped: u64) -> Result<(), Exit> {
        tracing::debug!(skipped, "websocket logs lagged");
        let targets: Vec<String> = self
            .subs
            .iter()
            .filter(|(_, s)| s.channels.contains(&Channel::Logs))
            .map(|(id, _)| id.clone())
            .collect();
        for sub in targets {
            self.send(ServerMessage::LogsDropped {
                subscription: sub,
                count: skipped,
            })
            .await?;
        }
        Ok(())
    }

    /// Correlation ID of a video (cached), for the `correlation_ids` filter.
    async fn correlation_of(&mut self, video_id: i64) -> Option<String> {
        if let Some(c) = self.correlations.get(&video_id) {
            return c.clone();
        }
        let found = self
            .state
            .readers
            .read(move |c| Ok(videos::get(c, video_id)?.map(|v| v.correlation_id)))
            .await
            .map_err(|e| tracing::warn!(error = %e, "video lookup for progress failed"))
            .ok()
            .flatten();
        if self.correlations.len() > 1024 {
            self.correlations.clear();
        }
        self.correlations.insert(video_id, found.clone());
        found
    }

    async fn deliver_progress(&mut self, p: EncodeProgress) -> Result<(), Exit> {
        let needs = self
            .subs
            .values()
            .any(|s| s.channels.contains(&Channel::Progress) && s.filter.needs_correlation());
        let corr = if needs {
            self.correlation_of(p.video_id).await
        } else {
            None
        };
        let now = Instant::now();
        let interval = self.cfg.progress_interval;
        let mut out = Vec::new();
        for (sub_id, sub) in &mut self.subs {
            if !sub.channels.contains(&Channel::Progress)
                || !sub.filter.matches_progress(&p, corr.as_deref())
            {
                continue;
            }
            if sub.throttle.len() > 64 {
                sub.throttle.retain(|_, t| {
                    t.pending.is_some() || t.last_sent.is_some_and(|l| now - l < interval)
                });
            }
            let t = sub.throttle.entry(p.video_id).or_default();
            if t.last_sent.is_none_or(|l| now - l >= interval) {
                t.last_sent = Some(now);
                t.pending = None;
                out.push((sub_id.clone(), p.clone()));
            } else {
                // Keep only the newest; it goes out when the interval is over.
                t.pending = Some(p.clone());
            }
        }
        for (sub, progress) in out {
            self.send_progress(sub, progress).await?;
        }
        Ok(())
    }

    async fn send_progress(&mut self, sub: String, progress: EncodeProgress) -> Result<(), Exit> {
        self.send(ServerMessage::Progress {
            subscription: sub,
            event_type: PROGRESS_EVENT_TYPE,
            progress,
        })
        .await
    }

    /// When the next held-back progress message becomes due.
    fn next_flush(&self) -> Option<Instant> {
        self.subs
            .values()
            .flat_map(|s| s.throttle.values())
            .filter(|t| t.pending.is_some())
            .filter_map(|t| t.last_sent.map(|l| l + self.cfg.progress_interval))
            .min()
    }

    async fn flush_progress(&mut self) -> Result<(), Exit> {
        let now = Instant::now();
        let interval = self.cfg.progress_interval;
        let mut out = Vec::new();
        for (sub_id, sub) in &mut self.subs {
            for t in sub.throttle.values_mut() {
                if t.last_sent.is_some_and(|l| now - l >= interval)
                    && let Some(p) = t.pending.take()
                {
                    t.last_sent = Some(now);
                    out.push((sub_id.clone(), p));
                }
            }
        }
        for (sub, progress) in out {
            self.send_progress(sub, progress).await?;
        }
        Ok(())
    }
}

/// Describes the video of a stored event the way the live projection does, without a status
/// change (the status of the replayed event itself is no longer known).
fn describe_video(
    c: &Connection,
    env: &vp_common::generated::Envelope,
) -> Result<Option<VideoShort>, DbError> {
    let Some(ulid) = env.data.get("video_id").and_then(Value::as_str) else {
        return Ok(None);
    };
    Ok(videos::get_by_correlation(c, ulid)?.map(|v| VideoShort {
        id: v.id,
        status: v.status.as_str().to_owned(),
        status_changed: false,
        encode_status: v.encode_status.as_str().to_owned(),
        encode_status_changed: false,
    }))
}

/// Matching events after `since` (ascending) and whether more than `limit` matched.
fn collect_replay(
    c: &Connection,
    since: &str,
    filter: &Filter,
    limit: usize,
) -> Result<(Vec<StoredEvent>, bool), DbError> {
    let mut out = Vec::new();
    let mut cursor = since.to_owned();
    loop {
        let batch = events::after(c, &cursor, REPLAY_BATCH)?;
        let Some(last) = batch.last().map(|r| r.id.clone()) else {
            return Ok((out, false));
        };
        for rec in &batch {
            let env = match envelope_from(rec) {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(event = %rec.id, error = %e, "stored event skipped in replay");
                    continue;
                }
            };
            let video = describe_video(c, &env)?;
            let ev = StoredEvent {
                envelope: env,
                video,
            };
            if filter.matches_event(&ev) {
                if out.len() == limit {
                    return Ok((out, true));
                }
                out.push(ev);
            }
        }
        if batch.len() < REPLAY_BATCH {
            return Ok((out, false));
        }
        cursor = last;
    }
}
