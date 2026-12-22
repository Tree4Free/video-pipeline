//! Scriptable extensions that connect the pipeline to other systems.
//!
//! An extension is a folder with a [Rune](https://rune-rs.github.io/) script, `extension.rn`,
//! and optional assets such as JSON schemas and GraphQL queries. Its `meta()` function declares
//!
//! - **actions**: buttons in the web UI, with parameters, for a video, an artist or neither,
//! - **timers**: functions that run at an interval or on a cron schedule,
//! - **hooks**: functions that run after a video or artist event,
//! - **schemas** for its settings and for the data it attaches to videos and artists.
//!
//! Scripts talk to other systems through the host modules `http` and `graphql` and read the
//! catalog through `catalog`. They have no access to files outside their folder. The guide for
//! script authors is `docs/extensions.md`.
//!
//! Every call of a script function is a *run*: a row in the `extension_runs` table that is
//! queue and history at once. Runs of one extension never overlap.

mod entity;
mod files;
mod manifest;
mod registry;
pub mod schema;
mod script;
mod service;
#[cfg(test)]
mod tests;

pub use files::{FileInfo, TEMPLATES, Template};
pub use manifest::{Action, Manifest, Schedule, Target, Timer};
pub use service::{ExtensionInfo, Extensions};

/// Errors of the extension service.
#[derive(Debug, thiserror::Error)]
pub enum ExtensionError {
    #[error("not found: {0}")]
    NotFound(String),
    /// The input or the script is not valid.
    #[error("{0}")]
    Invalid(String),
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Db(#[from] vp_catalog::DbError),
}
