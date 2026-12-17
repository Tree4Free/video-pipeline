//! Core building blocks shared by all modules of the video pipeline server.
//!
//! - [`paths`]: logical paths relative to the storage root and the fixed folder layout.
//! - [`naming`]: comparison keys, letter groups and file name sanitizing.
//! - [`probe`]: `ffprobe` wrapper and the technical metadata model.
//! - [`config`]: static server configuration (TOML file plus environment).
//! - [`events`]: domain events and the in-process event bus.
//! - [`ids`]: strongly typed identifiers.

pub mod config;
pub mod events;
pub mod files;
pub mod ids;
pub mod naming;
pub mod paths;
pub mod probe;

pub use ids::{JobId, VideoId};
