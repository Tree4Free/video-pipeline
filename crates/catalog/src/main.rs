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
        Some(Command::Replay {
            sorter_config,
            allow_partial,
            batch,
        }) => {
            vp_common::telemetry::init("catalog")?;
            return match server::replay_from_cli(
                &cli.server.db,
                sorter_config.as_deref(),
                allow_partial,
                batch as usize,
            )
            .await
            {
                Ok(()) => Ok(()),
                Err(e) => {
                    eprintln!("error: {e:#}");
                    let usage = matches!(
                        e.downcast_ref::<vp_catalog::replay::ReplayError>(),
                        Some(
                            vp_catalog::replay::ReplayError::NotEmpty(_)
                                | vp_catalog::replay::ReplayError::Partial(_)
                        )
                    );
                    std::process::exit(if usage { 2 } else { 1 });
                }
            };
        }
        Some(Command::Backup { out }) => {
            return server::backup_from_cli(&cli.server.db, &out);
        }
        None => {}
    }
    vp_common::telemetry::init("catalog")?;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        commit = env!("VP_GIT_COMMIT"),
        "starting vp-catalog"
    );
    let config = cli
        .server
        .into_config(std::env::var("VP_CATALOG_PASSWORD_HASH").ok())?;
    let runtime = Runtime::start(
        ServiceInfo {
            service: ServiceName::Catalog,
            version: env!("CARGO_PKG_VERSION"),
            commit: env!("VP_GIT_COMMIT"),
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
