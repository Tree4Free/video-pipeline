//! The worker loop: handshake, lease, hash, report.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use vp_hash_api::hashing::{self, HashProgress, Tools};
use vp_hash_api::{
    Capabilities, ErrorCode, FailRequest, HandshakeRequest, HandshakeResponse, HeartbeatRequest,
    JobLease, PROTOCOL_VERSION, ResultRequest, SourceAccess, WorkerInfo,
};

use crate::client::{Client, ClientError};
use crate::status::{Reporter, Status};

/// Settings of the worker.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub server: String,
    pub token: String,
    pub name: String,
    pub concurrency: u32,
    /// Accepted access modes in order of preference.
    pub access: Vec<SourceAccess>,
    /// Local mount point of the server's storage root (for `shared_path`).
    pub shared_root: Option<PathBuf>,
    /// Where downloads are stored while hashing.
    pub work_dir: PathBuf,
    pub tools: Tools,
    pub status: Reporter,
}

/// The worker cannot continue (wrong token, incompatible versions).
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Fatal {
    pub code: ErrorCode,
    pub message: String,
}

fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{code:?}"))
}

fn handshake_request(config: &WorkerConfig) -> HandshakeRequest {
    HandshakeRequest {
        protocol_version: PROTOCOL_VERSION,
        worker: WorkerInfo {
            name: config.name.clone(),
            version: crate::VERSION.to_owned(),
            platform: Some(format!(
                "{}-{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            )),
        },
        hasher: hashing::hasher_info(),
        capabilities: Capabilities {
            max_concurrent: config.concurrency.max(1),
            source_access: config.access.clone(),
            hwaccel: Vec::new(),
        },
    }
}

/// Sleeps; `true` if shutdown was requested.
async fn sleep_or_stop(shutdown: &CancellationToken, d: Duration) -> bool {
    tokio::select! {
        () = shutdown.cancelled() => true,
        () = tokio::time::sleep(d) => false,
    }
}

/// Handshake with retries. `Ok(None)` on shutdown.
async fn connect(
    client: &Client,
    config: &WorkerConfig,
    shutdown: &CancellationToken,
) -> Result<Option<HandshakeResponse>, Fatal> {
    let mut backoff = Duration::from_secs(2);
    loop {
        config.status.emit(Status::Connecting {
            server: &config.server,
        });
        match client.handshake(&handshake_request(config)).await {
            Ok(resp) => return Ok(Some(resp)),
            Err(ClientError::Api { code, message, .. })
                if matches!(
                    code,
                    ErrorCode::Unauthorized
                        | ErrorCode::ProtocolIncompatible
                        | ErrorCode::ProfileMismatch
                        | ErrorCode::HasherVersionUnsupported
                ) =>
            {
                return Err(Fatal { code, message });
            }
            Err(e) => {
                let (code, wait) = match e.code() {
                    Some(ErrorCode::WorkerDisabled) => {
                        ("worker_disabled".to_owned(), Duration::from_secs(60))
                    }
                    Some(c) => (code_name(c), backoff),
                    None => ("unreachable".to_owned(), backoff),
                };
                let message = e.to_string();
                tracing::warn!(error = %message, retry_in = ?wait, "handshake failed");
                config.status.emit(Status::Error {
                    code: &code,
                    message: &message,
                    fatal: false,
                });
                if sleep_or_stop(shutdown, wait).await {
                    return Ok(None);
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
    }
}

/// Runs until `shutdown` is cancelled or a fatal error occurs.
pub async fn run(config: WorkerConfig, shutdown: CancellationToken) -> Result<(), Fatal> {
    let mut client = Client::new(&config.server, &config.token).map_err(|e| Fatal {
        code: ErrorCode::BadRequest,
        message: e.to_string(),
    })?;
    std::fs::create_dir_all(&config.work_dir).map_err(|e| Fatal {
        code: ErrorCode::BadRequest,
        message: format!("work directory {}: {e}", config.work_dir.display()),
    })?;
    let config = Arc::new(config);
    let mut tasks: JoinSet<()> = JoinSet::new();

    'session: loop {
        client.set_session(None);
        let Some(session) = connect(&client, &config, &shutdown).await? else {
            break 'session;
        };
        client.set_session(Some(session.session_id.clone()));
        let access = match session.source_access {
            SourceAccess::Download => "download",
            SourceAccess::SharedPath => "shared_path",
        };
        tracing::info!(
            worker = %session.worker_id,
            server = %session.server_version,
            profile = %session.profile_id,
            slots = session.max_concurrent,
            access,
            "connected"
        );
        config.status.emit(Status::Connected {
            worker_id: &session.worker_id,
            server_version: &session.server_version,
            profile_id: &session.profile_id,
            max_concurrent: session.max_concurrent,
            source_access: access,
        });
        let session = Arc::new(session);
        let mut idle_reported = false;
        let mut backoff = Duration::from_secs(2);

        loop {
            while tasks.try_join_next().is_some() {}
            let free = (session.max_concurrent as usize).saturating_sub(tasks.len());
            if free == 0 {
                tokio::select! {
                    () = shutdown.cancelled() => break 'session,
                    _ = tasks.join_next() => continue,
                }
            }
            let leased = tokio::select! {
                () = shutdown.cancelled() => break 'session,
                r = client.lease(free as u32, 25) => r,
            };
            match leased {
                Ok(jobs) if jobs.is_empty() => {
                    if !idle_reported && tasks.is_empty() {
                        config.status.emit(Status::Idle);
                        idle_reported = true;
                    }
                    backoff = Duration::from_secs(2);
                }
                Ok(jobs) => {
                    idle_reported = false;
                    backoff = Duration::from_secs(2);
                    for job in jobs {
                        tasks.spawn(run_job(
                            client.clone(),
                            config.clone(),
                            session.clone(),
                            job,
                            shutdown.clone(),
                        ));
                    }
                }
                Err(e) => match e.code() {
                    Some(ErrorCode::SessionExpired) | Some(ErrorCode::WorkerDisabled) => {
                        tracing::warn!(error = %e, "session ended, reconnecting");
                        continue 'session;
                    }
                    Some(ErrorCode::Unauthorized) => {
                        return Err(Fatal {
                            code: ErrorCode::Unauthorized,
                            message: e.to_string(),
                        });
                    }
                    _ => {
                        tracing::warn!(error = %e, retry_in = ?backoff, "lease failed");
                        if sleep_or_stop(&shutdown, backoff).await {
                            break 'session;
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                    }
                },
            }
        }
    }

    tasks.shutdown().await;
    // Closing the session puts running jobs back into the queue right away.
    if let Err(e) = client.close().await {
        tracing::debug!(error = %e, "closing the session failed");
    }
    config.status.emit(Status::Stopped);
    Ok(())
}

/// A file name that is safe for the work directory.
fn temp_name(job: &JobLease) -> String {
    let clean: String = job
        .source
        .file_name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    format!("job-{}-{clean}", job.job_id)
}

/// Path of the job's file below the shared mount.
fn shared_path(root: &Path, logical: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for seg in logical.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') {
            return None;
        }
        path.push(seg);
    }
    Some(path)
}

async fn report_failure(
    client: &Client,
    config: &WorkerConfig,
    job_id: i64,
    retryable: bool,
    message: &str,
) {
    tracing::warn!(job = job_id, retryable, message, "job failed");
    config.status.emit(Status::JobFailed {
        job_id,
        message,
        retryable,
    });
    let req = FailRequest {
        retryable,
        message: message.chars().take(2000).collect(),
        detail: None,
    };
    if let Err(e) = client.fail(job_id, &req).await {
        tracing::warn!(job = job_id, error = %e, "reporting the failure failed");
    }
}

async fn run_job(
    client: Client,
    config: Arc<WorkerConfig>,
    session: Arc<HandshakeResponse>,
    job: JobLease,
    shutdown: CancellationToken,
) {
    let job_id = job.job_id;
    config.status.emit(Status::JobStarted {
        job_id,
        file: &job.source.file_name,
    });
    let started = Instant::now();

    let (path, temp) = match session.source_access {
        SourceAccess::SharedPath => {
            let Some(path) = config
                .shared_root
                .as_deref()
                .and_then(|root| shared_path(root, &job.source.path))
            else {
                report_failure(
                    &client,
                    &config,
                    job_id,
                    true,
                    "invalid path or no shared mount configured",
                )
                .await;
                return;
            };
            if !path.is_file() {
                let msg = format!("file not found on the shared mount: {}", path.display());
                report_failure(&client, &config, job_id, true, &msg).await;
                return;
            }
            (path, None)
        }
        SourceAccess::Download => {
            let target = config.work_dir.join(temp_name(&job));
            if let Err(e) = client.download(&job, &target).await {
                let _ = tokio::fs::remove_file(&target).await;
                if e.code() == Some(ErrorCode::LeaseLost) {
                    tracing::warn!(job = job_id, "lease lost during download");
                    return;
                }
                report_failure(
                    &client,
                    &config,
                    job_id,
                    true,
                    &format!("download failed: {e}"),
                )
                .await;
                return;
            }
            (target.clone(), Some(target))
        }
    };

    let (tx, mut rx) = mpsc::unbounded_channel::<HashProgress>();
    let profile = session.profile.clone();
    let tools = config.tools.clone();
    let hash_path = path.clone();
    let mut work = tokio::task::spawn_blocking(move || {
        hashing::hash_file(&profile, &tools, &hash_path, |p| {
            let _ = tx.send(p);
        })
    });

    let mut ticker = tokio::time::interval(Duration::from_secs(u64::from(
        session.heartbeat_seconds.max(1),
    )));
    ticker.tick().await;
    let mut last = HashProgress {
        frames_hashed: 0,
        percent: None,
    };
    let mut lease_lost = false;
    let outcome = loop {
        tokio::select! {
            r = &mut work => break Some(r),
            Some(p) = rx.recv() => last = p,
            _ = ticker.tick(), if !lease_lost => {
                let req = HeartbeatRequest { frames_hashed: last.frames_hashed, percent: last.percent };
                match client.heartbeat(job_id, &req).await {
                    Ok(_) => {}
                    Err(e) if e.code() == Some(ErrorCode::LeaseLost) => {
                        tracing::warn!(job = job_id, "lease lost; the result will be discarded");
                        lease_lost = true;
                    }
                    Err(e) => tracing::warn!(job = job_id, error = %e, "heartbeat failed"),
                }
                config.status.emit(Status::Progress {
                    job_id,
                    percent: last.percent.unwrap_or(0.0),
                    frames: last.frames_hashed,
                });
            }
            () = shutdown.cancelled() => break None,
        }
    };
    if let Some(temp) = &temp {
        let _ = tokio::fs::remove_file(temp).await;
    }
    let Some(outcome) = outcome else {
        return;
    };
    if lease_lost {
        return;
    }
    match outcome {
        Ok(Ok(frames)) => {
            let count = frames.len() as u64;
            let req = ResultRequest {
                profile_id: session.profile_id.clone(),
                hasher_version: hashing::HASHER_VERSION.to_owned(),
                frames,
                elapsed_s: started.elapsed().as_secs_f64(),
            };
            let mut attempt = 0;
            loop {
                match client.result(job_id, &req).await {
                    Ok(_) => {
                        config.status.emit(Status::JobDone {
                            job_id,
                            frames: count,
                            elapsed_s: req.elapsed_s,
                        });
                        break;
                    }
                    Err(ClientError::Transport(e)) if attempt < 3 => {
                        attempt += 1;
                        tracing::warn!(job = job_id, error = %e, "sending the result failed, retrying");
                        tokio::time::sleep(Duration::from_secs(2 << attempt)).await;
                    }
                    Err(e) => {
                        tracing::warn!(job = job_id, error = %e, "result not accepted");
                        let msg = e.to_string();
                        config.status.emit(Status::JobFailed {
                            job_id,
                            message: &msg,
                            retryable: true,
                        });
                        break;
                    }
                }
            }
        }
        Ok(Err(e)) => {
            report_failure(&client, &config, job_id, e.is_retryable(), &e.to_string()).await
        }
        Err(join) => report_failure(&client, &config, job_id, true, &join.to_string()).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_paths_stay_below_the_root() {
        let root = Path::new("/mnt/videos");
        assert_eq!(
            shared_path(root, "work/1/a b.mp4").unwrap(),
            Path::new("/mnt/videos/work/1/a b.mp4")
        );
        assert!(shared_path(root, "work/../etc/passwd").is_none());
        assert!(shared_path(root, "/abs").is_none());
        assert!(shared_path(root, "a\\b").is_none());
    }
}
