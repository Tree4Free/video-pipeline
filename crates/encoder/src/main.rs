//! vp-encoder: Encoding, Dekodier-Prüfung
//!
//! Siehe docs/design-doc.md und crates/encoder/README.md.

use clap::{Parser, Subcommand};
use vp_common::generated::ServiceName;
use vp_common::nats::StreamSetup;
use vp_common::runtime::{Runtime, RuntimeArgs, ServiceInfo};
use vp_encoder::config::ToolPaths;

#[derive(Debug, Parser)]
#[command(name = "vp-encoder", version, about)]
struct Cli {
    #[command(flatten)]
    runtime: RuntimeArgs,
    /// Pfade der externen Werkzeuge (hostabhängig, nicht Teil der Konfiguration).
    #[command(flatten)]
    tools: ToolPaths,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Benchmark: Profile, Speed-Stufen und `parallel_jobs` an einem Videoset messen.
    /// Braucht weder NATS noch `/data`.
    Bench(vp_encoder::bench::BenchArgs),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    vp_common::telemetry::init("encoder")?;
    if let Some(Command::Bench(args)) = cli.command {
        return vp_encoder::bench::run_cli(args, cli.tools).await;
    }
    vp_encoder::devfaults::warn_if_active();
    tracing::info!(tools = ?cli.tools, "Werkzeugpfade");
    let runtime = Runtime::start(
        ServiceInfo {
            service: ServiceName::Encoder,
            version: env!("CARGO_PKG_VERSION"),
            commit: env!("VP_GIT_COMMIT"),
            stream_setup: StreamSetup::CreateOnly,
        },
        cli.runtime,
    )
    .await?;
    vp_encoder::service::run(runtime, cli.tools).await
}
