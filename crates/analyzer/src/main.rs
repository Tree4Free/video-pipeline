//! vp-analyzer: Inbox-Watcher, Ingest, Probe, Rejects, Duplikat-Entscheidung
//!
//! Siehe docs/design-doc.md und crates/analyzer/README.md.

use anyhow::Context as _;
use clap::Parser;
use vp_analyzer::lock::InstanceLock;
use vp_analyzer::protected::ProtectedDirs;
use vp_common::generated::ServiceName;
use vp_common::nats::StreamSetup;
use vp_common::runtime::{Runtime, RuntimeArgs, ServiceInfo};

#[derive(Debug, Parser)]
#[command(name = "vp-analyzer", version, about)]
struct Cli {
    #[command(flatten)]
    runtime: RuntimeArgs,
    /// Inbox subfolders (globs relative to the inbox, comma or newline separated) that the
    /// empty-folder cleanup never removes; combined with `analyzer.inbox.protected_dirs`.
    #[arg(long, env = vp_analyzer::protected::ENV_VAR, default_value = "")]
    inbox_protected_dirs: String,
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
    let protected = ProtectedDirs::new(vp_analyzer::protected::split_list(
        &cli.inbox_protected_dirs,
    ));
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
    vp_analyzer::service::run(runtime, protected).await
}
