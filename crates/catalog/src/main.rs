//! vp-catalog: Einziger Schreiber von catalog.db, Event-Log, REST/WebSocket-API, liefert Web-UI aus
//!
//! Siehe docs/design-doc.md und crates/catalog/README.md.

use clap::Parser;
use vp_catalog::server::{self, config::Cli, config::Command};
use vp_common::generated::ServiceName;
use vp_common::nats::StreamSetup;
use vp_common::runtime::{Runtime, ServiceInfo};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::HashPassword) => return server::hash_password_from_stdin(),
        Some(Command::Rebuild { sorter_config }) => {
            // The writer handle blocks on a channel: not allowed on a runtime thread.
            let db = cli.server.db.clone();
            return tokio::task::spawn_blocking(move || {
                server::rebuild_from_cli(&db, sorter_config.as_deref())
            })
            .await?;
        }
        Some(Command::Backup { out }) => {
            return server::backup_from_cli(&cli.server.db, &out);
        }
        None => {}
    }
    vp_common::telemetry::init("catalog")?;
    let config = cli
        .server
        .into_config(std::env::var("VP_CATALOG_PASSWORD_HASH").ok())?;
    let runtime = Runtime::start(
        ServiceInfo {
            service: ServiceName::Catalog,
            version: env!("CARGO_PKG_VERSION"),
            stream_setup: StreamSetup::CreateOrUpdate,
        },
        cli.runtime,
    )
    .await?;
    // HTTP-Server und Laufzeit enden gemeinsam: Signal -> Token -> beide.
    let token = runtime.shutdown.clone();
    let served = server::run(
        config,
        runtime.storage_root.clone(),
        token.clone(),
        Some(runtime.js.clone()),
        Some(runtime.publisher.clone()),
        Some(runtime.client.clone()),
        Some(runtime.health()),
    )
    .await;
    token.cancel();
    runtime.run_until_shutdown().await?;
    served
}
