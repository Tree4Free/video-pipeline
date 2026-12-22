//! SQLite catalog of the video pipeline.
//!
//! The server is the only process that opens the database, so a single connection behind
//! a mutex is enough; blocking calls run on Tokio's blocking pool via [`Db::call`].
//!
//! Modules:
//! - [`schema`]: migrations (`PRAGMA user_version`).
//! - [`jobs`]: the persistent work queue that replaces the message broker.
//! - [`videos`], [`artists`], [`frames`], [`duplicates`], [`events`], [`settings`],
//!   [`hash_workers`], [`extensions`], [`external_data`]: repositories.

pub mod artists;
pub mod db;
pub mod duplicates;
pub mod events;
pub mod extensions;
pub mod external_data;
pub mod files;
pub mod frames;
pub mod hash_runs;
pub mod hash_workers;
pub mod jobs;
pub mod schema;
pub mod settings;
pub mod time;
pub mod videos;

pub use db::{Db, DbError};
