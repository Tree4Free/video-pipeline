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
    /// The worker's settings on the server, after the handshake and whenever they change
    /// there (only with `--sync-settings`). The app stores them as its own settings.
    Settings {
        name: &'a str,
        max_concurrent: u32,
        weight: u32,
        revision: u64,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// One line per variant. The macOS app parses the same file in its tests
    /// (`macos-app/Tests/HashWorkerCoreTests/Fixtures/status-lines.jsonl`), so a change here
    /// that the app would not understand fails one of the two test suites. Regenerate with
    /// `UPDATE_FIXTURES=1 cargo test -p vp-hash-worker status`.
    #[test]
    fn status_lines_match_the_app_fixture() {
        let samples = [
            Status::Connecting {
                server: "http://nas.local:8080",
            },
            Status::Connected {
                worker_id: "macbook",
                server_version: "0.1.0 (3f2a9c1e5b7d)",
                profile_id: "vpdq-1",
                max_concurrent: 2,
                source_access: "shared_path",
            },
            Status::Settings {
                name: "MacBook Pro",
                max_concurrent: 4,
                weight: 80,
                revision: 3,
            },
            Status::Idle,
            Status::JobStarted {
                job_id: 42,
                file: "work/7/original.mkv",
            },
            Status::Progress {
                job_id: 42,
                percent: 37.5,
                frames: 120,
            },
            Status::JobDone {
                job_id: 42,
                frames: 320,
                elapsed_s: 12.25,
            },
            Status::JobFailed {
                job_id: 43,
                message: "ffmpeg failed",
                retryable: true,
            },
            Status::Error {
                code: "unauthorized",
                message: "the token is not valid",
                fatal: true,
            },
            Status::Stopped,
        ];
        let text: String = samples
            .iter()
            .map(|s| serde_json::to_string(s).unwrap() + "\n")
            .collect();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../macos-app/Tests/HashWorkerCoreTests/Fixtures/status-lines.jsonl");
        if std::env::var_os("UPDATE_FIXTURES").is_some() {
            std::fs::write(&path, &text).unwrap();
        }
        let expected = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text, expected,
            "run with UPDATE_FIXTURES=1 and update the app"
        );
    }
}
