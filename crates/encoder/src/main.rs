//! vp-encoder: Encoding, Dekodier-Prüfung
//!
//! Siehe docs/design-doc.md und crates/encoder/README.md.

use clap::Parser;
use vp_common::generated::ServiceName;
use vp_common::nats::StreamSetup;
use vp_common::runtime::{Runtime, RuntimeArgs, ServiceInfo};

#[derive(Debug, Parser)]
#[command(name = "vp-encoder", version, about)]
struct Cli {
    #[command(flatten)]
    runtime: RuntimeArgs,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    vp_common::telemetry::init("encoder")?;
    let runtime = Runtime::start(
        ServiceInfo {
            service: ServiceName::Encoder,
            version: env!("CARGO_PKG_VERSION"),
            stream_setup: StreamSetup::CreateOnly,
        },
        cli.runtime,
    )
    .await?;
    // Fachlogik folgt in eigenen Issues.
    runtime.run_until_shutdown().await?;
    Ok(())
}
