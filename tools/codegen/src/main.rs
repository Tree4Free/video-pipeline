//! `vp-codegen`: erzeugt aus `schemas/` die Rust-Typen, die Subject↔Payload-Registries
//! (Rust und Python) und das gebündelte Schema für `datamodel-codegen`.
//!
//! Aufruf über `tools/codegen.sh`.

mod bundle;
mod registry;
mod rust;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Erzeugt Rust-Typen und Registries aus schemas/")]
struct Args {
    /// Repository-Wurzel (enthält `schemas/`, `crates/`, `python/`).
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Zieldatei für das gebündelte Schema (Eingabe für datamodel-codegen).
    #[arg(long)]
    bundle_out: Option<PathBuf>,
}

fn write(path: &Path, content: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, content).with_context(|| format!("schreibe {}", path.display()))
}

fn main() -> Result<()> {
    let args = Args::parse();
    let schemas = args.root.join("schemas");
    let bundled = bundle::bundle(&schemas)?;
    let catalog: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(schemas.join("catalog.json"))?)?;

    let types = rust::generate(&bundled)?;
    let gen_dir = args.root.join("crates/common/src/generated");
    write(
        &gen_dir.join("types.rs"),
        &format!("// {}\n{types}", registry::HEADER),
    )?;
    write(&gen_dir.join("registry.rs"), &registry::rust(&catalog)?)?;
    write(
        &args
            .root
            .join("python/hash-service/src/hash_service/models/registry.py"),
        &registry::python(&catalog)?,
    )?;
    if let Some(out) = args.bundle_out {
        write(&out, &(serde_json::to_string_pretty(&bundled)? + "\n"))?;
    }
    Ok(())
}
