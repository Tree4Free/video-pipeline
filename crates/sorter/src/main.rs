//! vp-sorter: Bibliothek, Künstlerliste, Papierkorb
//!
//! Siehe docs/design-doc.md und crates/sorter/README.md.

use clap::{Parser, Subcommand};
use vp_common::generated::ServiceName;
use vp_common::nats::StreamSetup;
use vp_common::runtime::{Runtime, RuntimeArgs, ServiceInfo};

#[derive(Debug, Parser)]
#[command(name = "vp-sorter", version, about)]
struct Cli {
    #[command(flatten)]
    runtime: RuntimeArgs,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Vorlauf: Künstler aus Dateinamen sammeln und die Prognose für `_Unsortiert` zeigen
    /// (ohne NATS, nur lesend).
    Prerun(vp_sorter::cli::PrerunArgs),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Some(Command::Prerun(args)) = &cli.command {
        print!("{}", vp_sorter::cli::run_prerun(args)?);
        return Ok(());
    }
    vp_common::telemetry::init("sorter")?;
    let runtime = Runtime::start(
        ServiceInfo {
            service: ServiceName::Sorter,
            version: env!("CARGO_PKG_VERSION"),
            stream_setup: StreamSetup::CreateOnly,
        },
        cli.runtime,
    )
    .await?;
    vp_sorter::service::run(runtime).await
}
