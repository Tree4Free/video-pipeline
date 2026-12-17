//! `vp-server`: the video pipeline in one binary.

use std::path::PathBuf;

use anyhow::Context;
use clap::{Parser, Subcommand};
use vp_core::config::ServerConfig;

mod app;
mod cli_import;
mod cli_workers;
#[cfg(test)]
mod decision_tests;
#[cfg(test)]
mod e2e_tests;
mod hooks;
mod tasks;
#[cfg(test)]
mod web_tests;

#[derive(Debug, Parser)]
#[command(name = "vp-server", version = app::VERSION, about)]
struct Cli {
    /// TOML configuration file. Environment variables `VP_*` override its values.
    #[arg(long, short, env = "VP_CONFIG", global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the server (default).
    Serve,
    /// Check the configuration, the storage root and the database, then exit.
    Check,
    /// Import the existing library folder (videos and artists) into the catalog.
    Import(cli_import::ImportArgs),
    /// Write a consistent copy of the database to FILE (safe while the server runs).
    Backup {
        /// Target file; must not exist yet.
        file: PathBuf,
    },
    /// Manage hash workers.
    #[command(subcommand)]
    Worker(cli_workers::WorkerCommand),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cli = Cli::parse();
    let config = ServerConfig::load(cli.config.as_deref()).context("loading configuration")?;

    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => app::serve(config).await,
        Command::Check => {
            let app = app::App::open(config)?;
            println!(
                "ok: storage root {}, database {}",
                app.storage.root().display(),
                app.config.database_path().display()
            );
            Ok(())
        }
        Command::Import(args) => cli_import::run(&app::App::open(config)?, args).await,
        Command::Backup { file } => {
            let app = app::App::open(config)?;
            if file.exists() {
                anyhow::bail!("{} exists already", file.display());
            }
            let target = file.clone();
            app.db
                .call(move |c| {
                    c.execute("VACUUM INTO ?1", [target.to_string_lossy().as_ref()])?;
                    Ok(())
                })
                .await
                .with_context(|| format!("writing {}", file.display()))?;
            println!("database copied to {}", file.display());
            Ok(())
        }
        Command::Worker(cmd) => cli_workers::run(&app::App::open(config)?, cmd),
    }
}
