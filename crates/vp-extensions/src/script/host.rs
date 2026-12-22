//! State of the current run for the host functions.
//!
//! Scripts run synchronously on a blocking thread. The host functions find what they need
//! (HTTP client, database, log, cancellation) in a thread local that is set for the run.

use std::cell::RefCell;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;
use vp_catalog::{Db, extensions as repo};

use crate::manifest::Manifest;

const MAX_LOG_LINES: usize = 1000;
const MAX_LINE_CHARS: usize = 2000;
/// How often the log of a running script is written to the database.
const LOG_FLUSH: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    pub at: String,
    pub level: &'static str,
    pub message: String,
}

/// What only a run has; `meta()` is called without it.
pub struct RunCtx {
    pub run_id: i64,
    pub manifest: Arc<Manifest>,
    pub db: Db,
    pub client: reqwest::Client,
    pub handle: Handle,
    pub cancel: CancellationToken,
    pub deadline: Instant,
    /// Values that never appear in logs and messages.
    pub secrets: Vec<String>,
}

pub struct HostCtx {
    pub extension_id: String,
    pub dir: PathBuf,
    pub run: Option<RunCtx>,
    pub log: Vec<LogLine>,
    last_flush: Instant,
}

impl HostCtx {
    pub fn new(extension_id: &str, dir: PathBuf, run: Option<RunCtx>) -> Self {
        Self {
            extension_id: extension_id.to_owned(),
            dir,
            run,
            log: Vec::new(),
            last_flush: Instant::now(),
        }
    }
}

thread_local! {
    static HOST: RefCell<Option<HostCtx>> = const { RefCell::new(None) };
}

/// Runs `f` with `ctx` available to the host functions and gives the context back.
pub fn with_installed<R>(ctx: HostCtx, f: impl FnOnce() -> R) -> (R, HostCtx) {
    /// Clears the thread local even if a host function panics: the thread is reused.
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            HOST.with(|h| h.borrow_mut().take());
        }
    }
    HOST.with(|h| *h.borrow_mut() = Some(ctx));
    let reset = Reset;
    let result = f();
    let ctx = HOST
        .with(|h| h.borrow_mut().take())
        .expect("set above and only taken here");
    drop(reset);
    (result, ctx)
}

pub fn with_host<R>(f: impl FnOnce(&mut HostCtx) -> R) -> Result<R, String> {
    HOST.with(|h| h.borrow_mut().as_mut().map(f))
        .ok_or_else(|| "host functions are only available in a run".to_owned())
}

/// Access to the run. Fails in `meta()`, and once the run was cancelled or took too long.
pub fn with_run<R>(f: impl FnOnce(&HostCtx, &RunCtx) -> R) -> Result<R, String> {
    with_host(|h| {
        let run = h
            .run
            .as_ref()
            .ok_or("this function is not available in `meta()`")?;
        if run.cancel.is_cancelled() {
            return Err("the run was cancelled".to_owned());
        }
        if Instant::now() >= run.deadline {
            return Err(timeout_message(&run.manifest));
        }
        Ok(f(h, run))
    })?
}

fn timeout_message(m: &Manifest) -> String {
    format!(
        "the run took longer than {} s (raise `timeout` in `meta()`)",
        m.timeout.as_secs()
    )
}

/// Waits for `future`, but not longer than the run may take.
pub fn block_on<T>(future: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    let (handle, cancel, deadline, manifest) = with_run(|_, r| {
        (
            r.handle.clone(),
            r.cancel.clone(),
            r.deadline,
            r.manifest.clone(),
        )
    })?;
    handle.block_on(async {
        tokio::select! {
            () = cancel.cancelled() => Err("the run was cancelled".to_owned()),
            () = tokio::time::sleep_until(deadline.into()) => Err(timeout_message(&manifest)),
            r = future => r,
        }
    })
}

/// Replaces secrets, also in their percent-encoded form.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        let encoded: String = url::form_urlencoded::byte_serialize(secret.as_bytes()).collect();
        out = out.replace(secret, "***").replace(&encoded, "***");
    }
    out
}

/// Adds a line to the run's log.
pub fn log(level: &'static str, message: &str) {
    let _ = with_host(|h| {
        let secrets = h.run.as_ref().map(|r| r.secrets.as_slice());
        let mut message = redact(message, secrets.unwrap_or_default());
        if let Some((end, _)) = message.char_indices().nth(MAX_LINE_CHARS) {
            message.truncate(end);
            message.push('…');
        }
        let id = &h.extension_id;
        match level {
            "error" => tracing::error!(extension = %id, "{message}"),
            "warn" => tracing::warn!(extension = %id, "{message}"),
            "debug" => tracing::debug!(extension = %id, "{message}"),
            _ => tracing::info!(extension = %id, "{message}"),
        }
        let line = |level, message| LogLine {
            at: vp_catalog::time::now(),
            level,
            message,
        };
        match h.log.len() {
            n if n < MAX_LOG_LINES => h.log.push(line(level, message)),
            MAX_LOG_LINES => h.log.push(line(
                "warn",
                "log is full, further lines are dropped".into(),
            )),
            _ => return,
        }
        if let Some(run) = &h.run
            && h.last_flush.elapsed() >= LOG_FLUSH
        {
            h.last_flush = Instant::now();
            let (id, log) = (run.run_id, json!(h.log));
            if let Err(e) = run.db.call_blocking(|c| repo::set_log(c, id, &log)) {
                tracing::warn!(run = id, error = %e, "storing the run log failed");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_redacted() {
        assert_eq!(
            redact("GET /?key=a%2Fb and a/b", &["a/b".to_owned()]),
            "GET /?key=*** and ***"
        );
    }
}
