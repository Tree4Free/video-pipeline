//! Library part of `vp-hash-worker`: the API client and the worker loop, so other programs
//! (and tests) can embed a worker.

pub mod client;
pub mod status;
pub mod worker;

/// Worker version plus build commit.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("VP_GIT_COMMIT"), ")");
