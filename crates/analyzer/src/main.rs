//! vp-analyzer: Inbox-Watcher, Ingest, Probe, Rejects, Duplikat-Entscheidung
//!
//! Siehe docs/design-doc.md und crates/analyzer/README.md.

use anyhow::Context as _;
use clap::Parser;
use vp_analyzer::lock::InstanceLock;
use vp_common::generated::ServiceName;
use vp_common::nats::StreamSetup;
use vp_common::runtime::{Runtime, RuntimeArgs, ServiceInfo};

#[derive(Debug, Parser)]
#[command(name = "vp-analyzer", version, about)]
struct Cli {
    #[command(flatten)]
    runtime: RuntimeArgs,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    vp_common::telemetry::init("analyzer")?;
    // Genau eine Instanz: Sperre vor dem Verbinden holen und bis zum Ende halten.
    let storage_root = cli
        .runtime
        .storage_root
        .clone()
        .context("VP_STORAGE_ROOT ist nicht gesetzt")?;
    let _lock = InstanceLock::acquire(&storage_root.join("work"))?;
    let runtime = Runtime::start(
        ServiceInfo {
            service: ServiceName::Analyzer,
            version: env!("CARGO_PKG_VERSION"),
            commit: env!("VP_GIT_COMMIT"),
            stream_setup: StreamSetup::CreateOnly,
        },
        cli.runtime,
    )
    .await?;
    vp_analyzer::service::run(runtime).await
}
