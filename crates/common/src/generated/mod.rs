//! Aus `schemas/` erzeugte Typen und die Subject↔Payload-Registry.
//!
//! `types.rs` und `registry.rs` werden von `tools/codegen.sh` erzeugt und nie von Hand
//! geändert.

#[allow(clippy::all, clippy::pedantic, missing_docs, unused_imports, dead_code)]
mod types;

#[allow(clippy::all)]
mod registry;

pub use registry::*;
pub use types::*;
