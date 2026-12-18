//! Server side of the Hash Worker API (see `vp_hash_api` for the protocol).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use tower::ServiceExt;
use tower_http::services::ServeFile;
use vp_catalog::hash_workers::{self, HashWorker};
use vp_catalog::jobs::{self, Job, JobKind, JobState};
use vp_catalog::{DbError, videos};
use vp_core::JobId;
use vp_core::events::EventKind;
use vp_hash_api::compat::{self, CompatError, MIN_SUPPORTED_MINOR, PROTOCOL_VERSION};
use vp_hash_api::{
    BASE_PATH, ErrorBody, ErrorCode, FailRequest, HandshakeRequest, HandshakeResponse,
    HeartbeatRequest, HeartbeatResponse, JobLease, JobSource, LeaseRequest, LeaseResponse,
    ResultRequest, ResultResponse, SESSION_HEADER, SourceAccess, WorkerSettings, paths,
};

use crate::dispatcher::{LeaseError, LeaseParams};
use crate::results::{self, IntakeError};
use crate::{Hasher, tokens};

/// Longest long-poll a worker may ask for.
pub const MAX_WAIT: Duration = Duration::from_secs(30);

/// How often a session's `last_seen_at` is written to the catalog.
const TOUCH_INTERVAL: Duration = Duration::from_secs(15);

/// An error response of the API.
#[derive(Debug)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    pub details: Option<serde_json::Value>,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    fn details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = ErrorBody {
            error: self.code,
            message: self.message,
            details: self.details,
        };
        (status, Json(body)).into_response()
    }
}

impl From<DbError> for ApiError {
    fn from(e: DbError) -> Self {
        tracing::error!(error = %e, "hash worker API: database error");
        ApiError::new(ErrorCode::Internal, "internal error")
    }
}

impl From<IntakeError> for ApiError {
    fn from(e: IntakeError) -> Self {
        match e {
            IntakeError::LeaseLost(_) => ApiError::new(ErrorCode::LeaseLost, e.to_string()),
            IntakeError::Invalid(_) => ApiError::new(ErrorCode::InvalidResult, e.to_string()),
            IntakeError::Db(e) => e.into(),
        }
    }
}

type ApiResult<T> = Result<T, ApiError>;

/// An open session of a remote worker.
#[derive(Debug, Clone)]
struct Session {
    worker_id: String,
    access: SourceAccess,
    last_seen: Instant,
    last_touch: Instant,
}

/// State of the API router.
#[derive(Clone)]
pub struct ApiState {
    hasher: Hasher,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

impl std::fmt::Debug for ApiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiState").finish_non_exhaustive()
    }
}

impl ApiState {
    pub fn new(hasher: Hasher) -> Self {
        Self {
            hasher,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Workers with an open session and how they read files.
    pub fn connected_workers(&self) -> Vec<(String, SourceAccess)> {
        self.sessions()
            .values()
            .map(|s| (s.worker_id.clone(), s.access))
            .collect()
    }

    /// Drops sessions without a call for `idle`; their jobs go back to the queue.
    pub async fn sweep(&self, idle: Duration) {
        let expired: Vec<(String, Session)> = {
            let mut sessions = self.sessions();
            let ids: Vec<String> = sessions
                .iter()
                .filter(|(_, s)| s.last_seen.elapsed() > idle)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| sessions.remove(&id).map(|s| (id, s)))
                .collect()
        };
        for (_, session) in expired {
            tracing::info!(worker = %session.worker_id, "hash worker session expired");
            self.end_worker(&session.worker_id).await;
        }
    }

    /// Releases the worker's jobs and announces the disconnect.
    async fn end_worker(&self, worker_id: &str) {
        let id = worker_id.to_owned();
        if let Err(e) = self
            .hasher
            .db
            .call(move |c| jobs::release_owner(c, &id))
            .await
        {
            tracing::error!(error = %e, "releasing jobs of a worker failed");
        }
        self.hasher.dispatcher.forget(worker_id);
        self.hasher.bus.publish(
            None,
            EventKind::WorkerDisconnected {
                worker: worker_id.to_owned(),
            },
        );
    }
}

/// Router with all endpoints, to be nested under [`BASE_PATH`].
pub fn router(state: ApiState) -> Router {
    Router::new()
        .route(paths::HANDSHAKE, post(handshake))
        .route(paths::SESSION_CLOSE, post(close))
        .route(paths::LEASE, post(lease))
        .route(paths::SOURCE, get(source))
        .route(paths::HEARTBEAT, post(heartbeat))
        .route(paths::RESULT, post(result))
        .route(paths::FAIL, post(fail))
        .with_state(state)
}

/// Worker that owns the bearer token.
async fn authenticate(state: &ApiState, headers: &HeaderMap) -> ApiResult<HashWorker> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthorized, "missing bearer token"))?;
    let hash = tokens::hash(token);
    state
        .hasher
        .db
        .call(move |c| hash_workers::find_by_token_hash(c, &hash))
        .await?
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthorized, "unknown or revoked token"))
}

/// Worker and session of an authenticated request after the handshake.
async fn session(state: &ApiState, headers: &HeaderMap) -> ApiResult<(HashWorker, Session)> {
    let worker = authenticate(state, headers).await?;
    let id = headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::new(ErrorCode::SessionExpired, "missing session header"))?;
    let (session, touch) = {
        let mut sessions = state.sessions();
        let session = sessions
            .get_mut(id)
            .filter(|s| s.worker_id == worker.id)
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::SessionExpired,
                    "unknown session; perform the handshake again",
                )
            })?;
        session.last_seen = Instant::now();
        let touch = session.last_touch.elapsed() > TOUCH_INTERVAL;
        if touch {
            session.last_touch = Instant::now();
        }
        (session.clone(), touch)
    };
    if touch {
        let id = worker.id.clone();
        state
            .hasher
            .db
            .call(move |c| hash_workers::touch(c, &id, None))
            .await?;
    }
    Ok((worker, session))
}

/// The worker's settings as sent to it.
fn worker_settings(w: &HashWorker) -> WorkerSettings {
    WorkerSettings {
        name: w.name.clone(),
        max_concurrent: u32::try_from(w.max_concurrent.max(1)).unwrap_or(u32::MAX),
        weight: u32::try_from(w.weight.clamp(0, 100)).unwrap_or_default(),
        revision: u64::try_from(w.settings_rev).unwrap_or_default(),
    }
}

/// Longest worker name taken from a handshake.
const MAX_NAME_CHARS: usize = 100;

fn compat_error(e: CompatError) -> ApiError {
    let message = e.to_string();
    match e {
        CompatError::Protocol { .. } => ApiError::new(ErrorCode::ProtocolIncompatible, message)
            .details(serde_json::json!({
                "supported": {
                    "major": PROTOCOL_VERSION.major,
                    "min_minor": MIN_SUPPORTED_MINOR,
                    "max_minor": PROTOCOL_VERSION.minor,
                }
            })),
        CompatError::ProfileMismatch { .. } => ApiError::new(ErrorCode::ProfileMismatch, message),
        CompatError::HasherVersion {
            required_implementation,
            required_series,
            ..
        } => {
            ApiError::new(ErrorCode::HasherVersionUnsupported, message).details(serde_json::json!({
                "required_implementation": required_implementation,
                "required_series": required_series,
            }))
        }
    }
}

async fn handshake(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<HandshakeRequest>,
) -> ApiResult<Json<HandshakeResponse>> {
    let worker = authenticate(&state, &headers).await?;
    compat::check_protocol(req.protocol_version).map_err(compat_error)?;
    if !worker.enabled {
        return Err(ApiError::new(
            ErrorCode::WorkerDisabled,
            format!("worker {} is disabled on the server", worker.id),
        ));
    }
    let settings = state.hasher.settings().await?;
    let profile_details = serde_json::json!({
        "active_profile": settings.profile,
        "active_profile_id": settings.profile.id(),
    });
    compat::check_profile(&settings.profile, &req.hasher.profiles)
        .map_err(|e| compat_error(e).details(profile_details.clone()))?;
    compat::check_hasher(
        &settings.profile,
        &req.hasher.implementation,
        &req.hasher.version,
    )
    .map_err(compat_error)?;

    let access = req
        .capabilities
        .source_access
        .first()
        .copied()
        .unwrap_or(SourceAccess::Download);
    // Name and parallel jobs come from the worker on its first connection and whenever the
    // user changed them on a syncing worker; otherwise the server's values stand.
    let wish = i64::from(req.capabilities.max_concurrent.max(1));
    let syncs = req.settings_sync.is_some();
    let adopt = worker.awaits_first_connection() || req.settings_sync.is_some_and(|s| s.changed);
    let worker = if adopt {
        let name: String = req
            .worker
            .name
            .trim()
            .chars()
            .take(MAX_NAME_CHARS)
            .collect();
        let name = if name.is_empty() {
            worker.name.clone()
        } else {
            name
        };
        let id = worker.id.clone();
        let w = state
            .hasher
            .db
            .call(move |c| hash_workers::adopt_from_worker(c, &id, &name, wish))
            .await?;
        tracing::info!(
            worker = %w.id,
            name = %w.name,
            max_concurrent = w.max_concurrent,
            "took name and parallel jobs from the hash worker"
        );
        w
    } else {
        worker
    };
    // A syncing worker follows the server's limit; others get at most what they asked for.
    let granted = if syncs {
        worker.max_concurrent
    } else {
        wish.min(worker.max_concurrent)
    };

    // One session per worker: a new handshake replaces the old one.
    let replaced = {
        let mut sessions = state.sessions();
        let old: Vec<String> = sessions
            .iter()
            .filter(|(_, s)| s.worker_id == worker.id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &old {
            sessions.remove(id);
        }
        !old.is_empty()
    };
    if replaced {
        let id = worker.id.clone();
        state
            .hasher
            .db
            .call(move |c| jobs::release_owner(c, &id))
            .await?;
    }
    let session_id = tokens::generate().replacen(tokens::PREFIX, "vps_", 1);
    state.sessions().insert(
        session_id.clone(),
        Session {
            worker_id: worker.id.clone(),
            access,
            last_seen: Instant::now(),
            last_touch: Instant::now(),
        },
    );
    state
        .hasher
        .dispatcher
        .set_granted(&worker.id, (!syncs).then_some(granted));
    let info = serde_json::to_value(&req).ok();
    let id = worker.id.clone();
    state
        .hasher
        .db
        .call(move |c| hash_workers::touch(c, &id, info.as_ref()))
        .await?;
    state.hasher.bus.publish(
        None,
        EventKind::WorkerConnected {
            worker: worker.id.clone(),
        },
    );
    tracing::info!(
        worker = %worker.id,
        version = %req.worker.version,
        hasher = %req.hasher.version,
        ?access,
        granted,
        "hash worker connected"
    );
    let worker_settings = worker_settings(&worker);
    Ok(Json(HandshakeResponse {
        session_id,
        worker_id: worker.id,
        protocol_version: PROTOCOL_VERSION,
        server_version: state.hasher.server_version.clone(),
        profile_id: settings.profile.id(),
        profile: settings.profile,
        source_access: access,
        max_concurrent: granted as u32,
        lease_seconds: settings.lease_seconds,
        heartbeat_seconds: settings.heartbeat_seconds,
        settings: Some(worker_settings),
    }))
}

async fn close(State(state): State<ApiState>, headers: HeaderMap) -> ApiResult<StatusCode> {
    let (worker, _) = session(&state, &headers).await?;
    state.sessions().retain(|_, s| s.worker_id != worker.id);
    state.end_worker(&worker.id).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn to_lease(state: &ApiState, job: Job, profile_id: &str) -> ApiResult<JobLease> {
    let video_id = job
        .video_id
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "hash job without video"))?;
    let video = state
        .hasher
        .db
        .call(move |c| videos::get(c, video_id))
        .await?;
    let path = video
        .path
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "video has no file path"))?;
    // Files in `work/` are all named `original.<ext>`: show workers the name the video came
    // with instead.
    let file_name = if video.original_name.is_empty() {
        path.file_name().to_owned()
    } else {
        video.original_name
    };
    Ok(JobLease {
        job_id: job.id.0,
        video_id: video_id.0,
        profile_id: profile_id.to_owned(),
        source: JobSource {
            file_name,
            path: path.to_string(),
            download_url: format!("{BASE_PATH}{}", paths::job(paths::SOURCE, job.id.0)),
            size_bytes: video.size_bytes.and_then(|s| u64::try_from(s).ok()),
            sha256: video.sha256,
        },
        duration_s: video.probe.map(|p| p.duration_s),
        lease_expires_at: job.lease_expires_at.unwrap_or_else(chrono::Utc::now),
    })
}

async fn lease(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(req): Json<LeaseRequest>,
) -> ApiResult<Json<LeaseResponse>> {
    let (worker, _) = session(&state, &headers).await?;
    let settings = state.hasher.settings().await?;
    let params = LeaseParams {
        max_jobs: req.max_jobs.max(1) as usize,
        wait: Duration::from_secs(u64::from(req.wait_seconds)).min(MAX_WAIT),
        lease: chrono::Duration::seconds(i64::from(settings.lease_seconds)),
        yield_after: chrono::Duration::seconds(i64::from(settings.yield_seconds)),
        settings_rev: Some(worker.settings_rev),
    };
    let jobs = state
        .hasher
        .dispatcher
        .lease(&worker.id, params)
        .await
        .map_err(|e| match e {
            LeaseError::Disabled(_) => ApiError::new(ErrorCode::WorkerDisabled, e.to_string()),
            LeaseError::UnknownWorker(_) => ApiError::new(ErrorCode::Unauthorized, e.to_string()),
            LeaseError::Db(e) => e.into(),
        })?;
    // The long poll may have ended because the settings changed: send the current ones.
    let id = worker.id.clone();
    let worker = state
        .hasher
        .db
        .call(move |c| hash_workers::get(c, &id))
        .await?;
    let profile_id = settings.profile.id();
    let mut leases = Vec::with_capacity(jobs.len());
    for job in jobs {
        let video_id = job.video_id;
        leases.push(to_lease(&state, job, &profile_id).await?);
        state.hasher.bus.publish(
            video_id,
            EventKind::HashStarted {
                worker: worker.id.clone(),
            },
        );
    }
    Ok(Json(LeaseResponse {
        jobs: leases,
        settings: Some(worker_settings(&worker)),
    }))
}

/// Job of this worker's lease, or `lease_lost`.
async fn leased_job(state: &ApiState, worker: &str, id: i64) -> ApiResult<Job> {
    let job_id = JobId(id);
    let job = state
        .hasher
        .db
        .call(move |c| jobs::get(c, job_id))
        .await
        .map_err(|e| match e {
            DbError::NotFound(m) => ApiError::new(ErrorCode::NotFound, m),
            e => e.into(),
        })?;
    if job.kind != JobKind::Hash
        || job.state != JobState::Running
        || job.lease_owner.as_deref() != Some(worker)
    {
        return Err(ApiError::new(
            ErrorCode::LeaseLost,
            format!("job {id} is not leased by this worker"),
        ));
    }
    Ok(job)
}

async fn source(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    request: Request,
) -> ApiResult<Response> {
    let (worker, _) = session(&state, request.headers()).await?;
    let job = leased_job(&state, &worker.id, id).await?;
    let video_id = job
        .video_id
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "job has no video"))?;
    let video = state
        .hasher
        .db
        .call(move |c| videos::get(c, video_id))
        .await?;
    let path = video
        .path
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "video has no file"))?;
    let physical = state
        .hasher
        .storage
        .resolve_existing(&path)
        .map_err(|e| ApiError::new(ErrorCode::NotFound, e.to_string()))?;
    // ServeFile never fails; I/O errors become error responses.
    let Ok(response) = ServeFile::new(physical).oneshot(request).await;
    Ok(response.into_response())
}

async fn heartbeat(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(req): Json<HeartbeatRequest>,
) -> ApiResult<Json<HeartbeatResponse>> {
    let (worker, _) = session(&state, &headers).await?;
    let job = leased_job(&state, &worker.id, id).await?;
    let settings = state.hasher.settings().await?;
    let lease = chrono::Duration::seconds(i64::from(settings.lease_seconds));
    let owner = worker.id.clone();
    let expires = state
        .hasher
        .db
        .call(move |c| jobs::extend_lease(c, JobId(id), &owner, lease, chrono::Utc::now()))
        .await
        .map_err(|e| match e {
            DbError::Conflict(m) => ApiError::new(ErrorCode::LeaseLost, m),
            e => e.into(),
        })?;
    state.hasher.bus.publish(
        job.video_id,
        EventKind::HashProgress {
            worker: worker.id.clone(),
            percent: req.percent.unwrap_or(0.0),
        },
    );
    Ok(Json(HeartbeatResponse {
        lease_expires_at: expires,
        settings: Some(worker_settings(&worker)),
    }))
}

async fn result(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(req): Json<ResultRequest>,
) -> ApiResult<Json<ResultResponse>> {
    let (worker, _) = session(&state, &headers).await?;
    let response = results::store_result(
        &state.hasher,
        JobId(id),
        &worker.id,
        &req.profile_id,
        &req.frames,
        Some(req.elapsed_s),
    )
    .await
    .map_err(|e| match e {
        IntakeError::Db(DbError::NotFound(m)) => ApiError::new(ErrorCode::NotFound, m),
        e => e.into(),
    })?;
    tracing::info!(
        worker = %worker.id,
        job = id,
        frames = response.frames_stored,
        elapsed_s = req.elapsed_s,
        "hash result received"
    );
    Ok(Json(response))
}

async fn fail(
    State(state): State<ApiState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(req): Json<FailRequest>,
) -> ApiResult<StatusCode> {
    let (worker, _) = session(&state, &headers).await?;
    leased_job(&state, &worker.id, id).await?;
    let message = match &req.detail {
        Some(d) => format!("{}: {d}", req.message),
        None => req.message.clone(),
    };
    results::record_failure(
        &state.hasher,
        JobId(id),
        &worker.id,
        req.retryable,
        &message,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HashHooks;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use std::pin::Pin;
    use vp_catalog::Db;
    use vp_catalog::jobs::NewJob;
    use vp_catalog::videos::{NewVideo, Origin, VideoStatus};
    use vp_core::VideoId;
    use vp_core::events::EventBus;
    use vp_core::paths::{LogicalPath, StorageRoot};
    use vp_hash_api::{Capabilities, FrameHash, HashProfile, HasherInfo, WorkerInfo};

    #[derive(Default)]
    struct RecordingHooks(Mutex<Vec<(VideoId, String)>>);

    impl HashHooks for RecordingHooks {
        fn hash_failed(
            &self,
            video_id: VideoId,
            message: String,
        ) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
            self.0.lock().unwrap().push((video_id, message));
            Box::pin(async {})
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        router: Router,
        hasher: Hasher,
        hooks: Arc<RecordingHooks>,
        token: String,
        video: VideoId,
        job: JobId,
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        storage.ensure_layout().unwrap();
        std::fs::create_dir_all(dir.path().join("work/1")).unwrap();
        std::fs::write(dir.path().join("work/1/original.mp4"), b"0123456789").unwrap();
        let db = Db::open_in_memory().unwrap();
        let token = tokens::generate();
        let token_hash = tokens::hash(&token);
        let (video, job) = db
            .call(move |c| {
                hash_workers::insert_remote(c, "mac", "Mac", &token_hash, 80, 2)?;
                let v = videos::insert(
                    c,
                    &NewVideo {
                        origin: Origin::Inbox,
                        original_name: "My Clip.mp4".into(),
                        inbox_relpath: None,
                        path: Some(LogicalPath::new("work/1/original.mp4").unwrap()),
                    },
                )?;
                let j = jobs::enqueue(c, &NewJob::new(JobKind::Hash, Some(v)))?;
                Ok((v, j))
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let hooks = Arc::new(RecordingHooks::default());
        let hasher = Hasher::new(
            db,
            EventBus::default(),
            storage,
            hooks.clone(),
            "test",
            Default::default(),
        );
        let router = Router::new().nest(BASE_PATH, router(ApiState::new(hasher.clone())));
        Fixture {
            _dir: dir,
            router,
            hasher,
            hooks,
            token,
            video,
            job,
        }
    }

    fn handshake_body(protocol: &str, implementation: &str, version: &str) -> serde_json::Value {
        let req = HandshakeRequest {
            protocol_version: protocol.parse().unwrap(),
            worker: WorkerInfo {
                name: "mac".into(),
                version: "1.0.0".into(),
                platform: None,
            },
            hasher: HasherInfo {
                implementation: implementation.into(),
                version: version.into(),
                profiles: vec![],
            },
            capabilities: Capabilities {
                max_concurrent: 4,
                source_access: vec![SourceAccess::Download],
                hwaccel: vec![],
            },
            settings_sync: None,
        };
        serde_json::to_value(req).unwrap()
    }

    fn sync_body(
        name: &str,
        max_concurrent: u32,
        revision: u64,
        changed: bool,
    ) -> serde_json::Value {
        let mut body = handshake_body("1.1", "video-hasher", "0.1.1");
        body["worker"]["name"] = name.into();
        body["capabilities"]["max_concurrent"] = max_concurrent.into();
        body["settings_sync"] = serde_json::json!({"revision": revision, "changed": changed});
        body
    }

    async fn handshake(f: &Fixture, body: serde_json::Value) -> HandshakeResponse {
        let (status, bytes) = call(f, "POST", "/handshake", None, Some(body)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn settings_sync_with_the_worker() {
        let f = fixture().await;
        // Added on the web page with only an id: the first handshake supplies the rest.
        let token = tokens::generate();
        let token_hash = tokens::hash(&token);
        f.hasher
            .db
            .call(move |c| {
                hash_workers::remove(c, "mac")?;
                hash_workers::insert_pending(c, "mac", &token_hash, 80)
            })
            .await
            .unwrap();
        let f = Fixture { token, ..f };

        let resp = handshake(&f, sync_body("MacBook Pro", 4, 0, false)).await;
        let settings = resp.settings.unwrap();
        assert_eq!(
            (
                settings.name.as_str(),
                settings.max_concurrent,
                settings.weight
            ),
            ("MacBook Pro", 4, 80)
        );
        assert_eq!(resp.max_concurrent, 4);
        let rev = settings.revision;
        assert!(rev > 0);

        // Changed on the web page: the next lease answer carries it, a reconnect keeps it.
        f.hasher
            .db
            .call(|c| hash_workers::update_settings(c, "mac", None, None, Some(6), None))
            .await
            .unwrap();
        let (status, body) = call(
            &f,
            "POST",
            "/jobs/lease",
            Some(&resp.session_id),
            Some(serde_json::json!({"max_jobs": 1, "wait_seconds": 0})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let lease: LeaseResponse = serde_json::from_slice(&body).unwrap();
        let settings = lease.settings.unwrap();
        assert_eq!(settings.max_concurrent, 6);
        assert!(settings.revision > rev);
        let resp = handshake(&f, sync_body("MacBook Pro", 4, rev, false)).await;
        assert_eq!(resp.max_concurrent, 6, "the server's value wins");
        assert_eq!(resp.settings.as_ref().unwrap().max_concurrent, 6);

        // Changed in the app: the worker's values win.
        let rev = resp.settings.unwrap().revision;
        let resp = handshake(&f, sync_body("Studio", 3, rev, true)).await;
        let settings = resp.settings.unwrap();
        assert_eq!(
            (settings.name.as_str(), settings.max_concurrent),
            ("Studio", 3)
        );
        assert!(settings.revision > rev);

        // A worker without sync gets at most what it asked for.
        let mut body = handshake_body("1.0", "video-hasher", "0.1.1");
        body["capabilities"]["max_concurrent"] = 2.into();
        assert_eq!(handshake(&f, body).await.max_concurrent, 2);
    }

    async fn call(
        f: &Fixture,
        method: &str,
        path: &str,
        session: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, Vec<u8>) {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("{BASE_PATH}{path}"))
            .header("authorization", format!("Bearer {}", f.token));
        if let Some(s) = session {
            req = req.header(SESSION_HEADER, s);
        }
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let resp = f.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, bytes)
    }

    fn json(bytes: &[u8]) -> serde_json::Value {
        serde_json::from_slice(bytes).unwrap()
    }

    async fn connect(f: &Fixture) -> String {
        let (status, body) = call(
            f,
            "POST",
            "/handshake",
            None,
            Some(handshake_body("1.0", "video-hasher", "0.1.1")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let resp: HandshakeResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(resp.worker_id, "mac");
        assert_eq!(resp.max_concurrent, 2, "limited by the server");
        assert_eq!(resp.profile_id, HashProfile::default().id());
        resp.session_id
    }

    #[tokio::test]
    async fn handshake_rejections() {
        let f = fixture().await;
        let (status, body) = call(
            &f,
            "POST",
            "/handshake",
            None,
            Some(handshake_body("2.0", "video-hasher", "0.1.1")),
        )
        .await;
        assert_eq!(status.as_u16(), 426);
        assert_eq!(json(&body)["error"], "protocol_incompatible");
        assert_eq!(json(&body)["details"]["supported"]["major"], 1);

        let (status, body) = call(
            &f,
            "POST",
            "/handshake",
            None,
            Some(handshake_body("1.0", "video-hasher", "0.2.0")),
        )
        .await;
        assert_eq!(status.as_u16(), 409);
        assert_eq!(json(&body)["error"], "hasher_version_unsupported");

        let mut wrong_profile = handshake_body("1.0", "video-hasher", "0.1.1");
        wrong_profile["hasher"]["profiles"] = serde_json::json!(["deadbeef"]);
        let (status, body) = call(&f, "POST", "/handshake", None, Some(wrong_profile)).await;
        assert_eq!(status.as_u16(), 409);
        assert_eq!(json(&body)["error"], "profile_mismatch");
        assert!(json(&body)["details"]["active_profile_id"].is_string());

        f.hasher
            .db
            .call(|c| hash_workers::update_settings(c, "mac", Some(false), None, None, None))
            .await
            .unwrap();
        let (status, body) = call(
            &f,
            "POST",
            "/handshake",
            None,
            Some(handshake_body("1.0", "video-hasher", "0.1.1")),
        )
        .await;
        assert_eq!(status.as_u16(), 403);
        assert_eq!(json(&body)["error"], "worker_disabled");

        let mut bad = f;
        bad.token = "vpw_nope".into();
        let (status, _) = call(
            &bad,
            "POST",
            "/handshake",
            None,
            Some(handshake_body("1.0", "video-hasher", "0.1.1")),
        )
        .await;
        assert_eq!(status.as_u16(), 401);
    }

    #[tokio::test]
    async fn full_job_flow() {
        let f = fixture().await;
        let session = connect(&f).await;

        let (status, body) = call(
            &f,
            "POST",
            "/jobs/lease",
            Some(&session),
            Some(serde_json::json!({"max_jobs": 4, "wait_seconds": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let leased: LeaseResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(leased.jobs.len(), 1);
        let lease = &leased.jobs[0];
        assert_eq!(lease.job_id, f.job.0);
        assert_eq!(lease.source.path, "work/1/original.mp4");
        assert_eq!(lease.source.file_name, "My Clip.mp4");

        let (status, body) = call(
            &f,
            "GET",
            &lease.source.download_url.replace(BASE_PATH, ""),
            Some(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"0123456789");

        let (status, _) = call(
            &f,
            "POST",
            &paths::job(paths::HEARTBEAT, f.job.0),
            Some(&session),
            Some(serde_json::json!({"frames_hashed": 3, "percent": 50.0})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let frames: Vec<FrameHash> = (0..3)
            .map(|i| FrameHash {
                frame_number: i * 10,
                timestamp_s: i as f64,
                quality: 90,
                hash: hex::encode([i as u8 * 85; 32]),
            })
            .collect();
        let result = ResultRequest {
            profile_id: lease.profile_id.clone(),
            hasher_version: "0.1.1".into(),
            frames,
            elapsed_s: 1.0,
        };
        let (status, body) = call(
            &f,
            "POST",
            &paths::job(paths::RESULT, f.job.0),
            Some(&session),
            Some(serde_json::to_value(&result).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(json(&body)["frames_stored"], 3);

        let video = f.video;
        let (status_v, match_job) = f
            .hasher
            .db
            .call(move |c| {
                Ok((
                    videos::get(c, video)?.status,
                    jobs::active_job(c, JobKind::Match, video)?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(status_v, VideoStatus::Hashed);
        assert!(match_job.is_some());

        // A repeated result is accepted but ignored.
        let (status, body) = call(
            &f,
            "POST",
            &paths::job(paths::RESULT, f.job.0),
            Some(&session),
            Some(serde_json::to_value(&result).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json(&body)["accepted"], false);

        let (status, _) = call(&f, "POST", "/session/close", Some(&session), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, body) = call(
            &f,
            "POST",
            "/jobs/lease",
            Some(&session),
            Some(serde_json::json!({"max_jobs": 1, "wait_seconds": 0})),
        )
        .await;
        assert_eq!(status.as_u16(), 410);
        assert_eq!(json(&body)["error"], "session_expired");
    }

    #[tokio::test]
    async fn invalid_result_and_failure() {
        let f = fixture().await;
        let session = connect(&f).await;
        call(
            &f,
            "POST",
            "/jobs/lease",
            Some(&session),
            Some(serde_json::json!({"max_jobs": 1, "wait_seconds": 1})),
        )
        .await;
        let (status, body) = call(
            &f,
            "POST",
            &paths::job(paths::RESULT, f.job.0),
            Some(&session),
            Some(serde_json::json!({
                "profile_id": "other", "hasher_version": "0.1.1", "elapsed_s": 1.0,
                "frames": [{"frame_number": 0, "timestamp_s": 0.0, "quality": 90, "hash": "00"}]
            })),
        )
        .await;
        assert_eq!(status.as_u16(), 422);
        assert_eq!(json(&body)["error"], "invalid_result");

        let (status, _) = call(
            &f,
            "POST",
            &paths::job(paths::FAIL, f.job.0),
            Some(&session),
            Some(serde_json::json!({"retryable": false, "message": "no video stream"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let failed = f.hooks.0.lock().unwrap().clone();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, f.video);

        // The job is gone from this worker: heartbeats report a lost lease.
        let (status, body) = call(
            &f,
            "POST",
            &paths::job(paths::HEARTBEAT, f.job.0),
            Some(&session),
            Some(serde_json::json!({"frames_hashed": 1})),
        )
        .await;
        assert_eq!(status.as_u16(), 409);
        assert_eq!(json(&body)["error"], "lease_lost");
    }

    #[tokio::test]
    async fn new_handshake_releases_old_session() {
        let f = fixture().await;
        let first = connect(&f).await;
        call(
            &f,
            "POST",
            "/jobs/lease",
            Some(&first),
            Some(serde_json::json!({"max_jobs": 1, "wait_seconds": 1})),
        )
        .await;
        let second = connect(&f).await;
        assert_ne!(first, second);
        let job = f.job;
        let state = f
            .hasher
            .db
            .call(move |c| jobs::get(c, job))
            .await
            .unwrap()
            .state;
        assert_eq!(state, JobState::Queued);
        let (status, _) = call(
            &f,
            "POST",
            "/jobs/lease",
            Some(&first),
            Some(serde_json::json!({"max_jobs": 1, "wait_seconds": 0})),
        )
        .await;
        assert_eq!(status.as_u16(), 410);
    }
}
