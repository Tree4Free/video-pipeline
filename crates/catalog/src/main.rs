//! vp-catalog: Einziger Schreiber von catalog.db, Event-Log, REST/WebSocket-API, liefert Web-UI aus
//!
//! Siehe docs/design-doc.md und crates/catalog/README.md.

use clap::Parser;
use vp_catalog::server::{self, config::Cli, config::Command};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Some(Command::HashPassword) = cli.command {
        return server::hash_password_from_stdin();
    }
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let config = cli
        .server
        .into_config(std::env::var("VP_CATALOG_PASSWORD_HASH").ok())?;
    server::run(config).await
}
