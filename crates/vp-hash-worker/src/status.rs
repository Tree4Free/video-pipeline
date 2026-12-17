//! Machine-readable status on stdout (`--status-json`), one JSON object per line.
//!
//! Used by the macOS menu bar app to show what the worker does. Logs go to stderr.

use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Status<'a> {
    /// Trying to reach the server.
    Connecting {
        server: &'a str,
    },
    /// Handshake succeeded.
    Connected {
        worker_id: &'a str,
        server_version: &'a str,
        profile_id: &'a str,
        max_concurrent: u32,
        source_access: &'a str,
    },
    /// No work right now.
    Idle,
    JobStarted {
        job_id: i64,
        file: &'a str,
    },
    Progress {
        job_id: i64,
        percent: f32,
        frames: u64,
    },
    JobDone {
        job_id: i64,
        frames: u64,
        elapsed_s: f64,
    },
    JobFailed {
        job_id: i64,
        message: &'a str,
        retryable: bool,
    },
    /// A problem; `fatal` means the worker exits.
    Error {
        code: &'a str,
        message: &'a str,
        fatal: bool,
    },
    Stopped,
}

/// Prints status lines when enabled.
#[derive(Debug, Clone, Copy)]
pub struct Reporter {
    pub enabled: bool,
}

impl Reporter {
    pub fn emit(&self, status: Status<'_>) {
        if self.enabled
            && let Ok(line) = serde_json::to_string(&status)
        {
            println!("{line}");
        }
    }
}
