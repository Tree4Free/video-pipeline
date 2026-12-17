//! `vp-hash-worker`: computes vPDQ hashes for a video pipeline server.
//!
//! Connects to the server's Hash Worker API, leases hash jobs, reads the videos (download or
//! a shared mount), hashes them with video-hasher and reports the frames.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use tokio_util::sync::CancellationToken;
use vp_hash_api::hashing::Tools;
use vp_hash_api::{SettingsSync, SourceAccess};

use vp_hash_worker::{VERSION, status, worker};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Access {
    /// Download each file over the API.
    Download,
    /// Read files from a mount of the server's storage root (`--shared-root`).
    Shared,
    /// Prefer the shared mount when `--shared-root` is set, else download.
    Auto,
}

#[derive(Debug, Parser)]
#[command(name = "vp-hash-worker", version = VERSION, about)]
struct Cli {
    /// Server origin, e.g. `http://nas.local:8080`.
    #[arg(long, env = "VP_SERVER_URL")]
    server: String,

    /// Worker token created on the server. Prefer `VP_WORKER_TOKEN` or `--token-file`.
    #[arg(
        long,
        env = "VP_WORKER_TOKEN",
        hide_env_values = true,
        conflicts_with = "token_file"
    )]
    token: Option<String>,

    /// File that contains the worker token.
    #[arg(long, env = "VP_WORKER_TOKEN_FILE")]
    token_file: Option<PathBuf>,

    /// Display name of this worker (default: host name).
    #[arg(long, env = "VP_WORKER_NAME")]
    name: Option<String>,

    /// Jobs to run in parallel (the server may grant fewer).
    #[arg(long, env = "VP_WORKER_CONCURRENCY", default_value_t = default_concurrency())]
    concurrency: u32,

    /// How to read video files.
    #[arg(long, env = "VP_WORKER_ACCESS", value_enum, default_value_t = Access::Auto)]
    access: Access,

    /// Local mount point of the server's storage root (e.g. `/Volumes/videos`).
    #[arg(long, env = "VP_SHARED_ROOT")]
    shared_root: Option<PathBuf>,

    /// Directory for downloaded files while they are hashed.
    #[arg(long, env = "VP_WORK_DIR")]
    work_dir: Option<PathBuf>,

    #[arg(long, env = "VP_FFMPEG", default_value = "ffmpeg")]
    ffmpeg: PathBuf,

    #[arg(long, env = "VP_FFPROBE", default_value = "ffprobe")]
    ffprobe: PathBuf,

    /// Follow the name and parallel jobs set on the server's Hash workers page. The server
    /// takes `--name` and `--concurrency` on the first connection; later changes on the server
    /// apply while the worker runs and are reported as `settings` status lines.
    #[arg(long, env = "VP_SYNC_SETTINGS")]
    sync_settings: bool,

    /// Revision of the settings last received from the server (with `--sync-settings`).
    #[arg(long, default_value_t = 0, requires = "sync_settings")]
    settings_revision: u64,

    /// `--name` or `--concurrency` were changed on this side since that revision: the server
    /// takes them instead of sending its own (with `--sync-settings`).
    #[arg(long, requires = "sync_settings")]
    settings_changed: bool,

    /// Print machine-readable status lines (JSON) on stdout.
    #[arg(long)]
    status_json: bool,

    /// Stop when stdin is closed. A supervising app keeps a pipe open to the worker's stdin;
    /// when the app ends for any reason, even `kill -9`, the pipe closes and the worker
    /// stops instead of running on without it.
    #[arg(long, env = "VP_EXIT_WITH_PARENT")]
    exit_with_parent: bool,
}

fn default_concurrency() -> u32 {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).max(1) as u32)
        .unwrap_or(1)
}

fn host_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|h| !h.trim().is_empty())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "hash-worker".to_owned())
}

fn access_modes(
    access: Access,
    shared_root: Option<&PathBuf>,
) -> anyhow::Result<Vec<SourceAccess>> {
    Ok(match (access, shared_root) {
        (Access::Download, _) => vec![SourceAccess::Download],
        (Access::Shared, Some(_)) => vec![SourceAccess::SharedPath],
        (Access::Shared, None) => anyhow::bail!("--access shared needs --shared-root"),
        (Access::Auto, Some(_)) => vec![SourceAccess::SharedPath, SourceAccess::Download],
        (Access::Auto, None) => vec![SourceAccess::Download],
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    let reporter = status::Reporter {
        enabled: cli.status_json,
    };

    let exit_with_parent = cli.exit_with_parent;
    let config = match build_config(cli, reporter) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            reporter.emit(status::Status::Error {
                code: "config",
                message: &format!("{e:#}"),
                fatal: true,
            });
            return ExitCode::from(2);
        }
    };

    let shutdown = CancellationToken::new();
    let token = shutdown.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("stopping");
        token.cancel();
    });

    if exit_with_parent {
        let token = shutdown.clone();
        std::thread::spawn(move || {
            wait_for_stdin_eof();
            tracing::info!("stdin closed, stopping");
            token.cancel();
        });
    }

    match worker::run(config, shutdown).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(fatal) => {
            let code = serde_json::to_value(fatal.code)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            eprintln!("error: {} ({code})", fatal.message);
            reporter.emit(status::Status::Error {
                code: &code,
                message: &fatal.message,
                fatal: true,
            });
            ExitCode::from(3)
        }
    }
}

fn build_config(cli: Cli, status: status::Reporter) -> anyhow::Result<worker::WorkerConfig> {
    let token = match (cli.token, cli.token_file) {
        (Some(t), _) => t,
        (None, Some(file)) => std::fs::read_to_string(&file)
            .map_err(|e| anyhow::anyhow!("reading {}: {e}", file.display()))?,
        (None, None) => anyhow::bail!("a worker token is required (--token or --token-file)"),
    };
    if token.trim().is_empty() {
        anyhow::bail!("the worker token is empty");
    }
    let access = access_modes(cli.access, cli.shared_root.as_ref())?;
    Ok(worker::WorkerConfig {
        server: cli.server,
        token: token.trim().to_owned(),
        name: cli.name.unwrap_or_else(host_name),
        concurrency: cli.concurrency.max(1),
        access,
        shared_root: cli.shared_root,
        sync: cli.sync_settings.then_some(SettingsSync {
            revision: cli.settings_revision,
            changed: cli.settings_changed,
        }),
        work_dir: cli
            .work_dir
            .unwrap_or_else(|| std::env::temp_dir().join("vp-hash-worker")),
        tools: Tools {
            ffmpeg: cli.ffmpeg,
            ffprobe: cli.ffprobe,
        },
        status,
    })
}

/// Blocks until stdin reaches end of file (or fails).
fn wait_for_stdin_eof() {
    use std::io::Read;
    let mut stdin = std::io::stdin().lock();
    let mut buf = [0u8; 256];
    while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
}

async fn wait_for_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_mode_selection() {
        let root = PathBuf::from("/mnt");
        assert_eq!(
            access_modes(Access::Auto, Some(&root)).unwrap(),
            [SourceAccess::SharedPath, SourceAccess::Download]
        );
        assert_eq!(
            access_modes(Access::Auto, None).unwrap(),
            [SourceAccess::Download]
        );
        assert!(access_modes(Access::Shared, None).is_err());
    }
}
