//! SQLite catalog of the video pipeline.
//!
//! The server is the only process that opens the database, so a single connection behind
//! a mutex is enough; blocking calls run on Tokio's blocking pool via [`Db::call`].
//!
//! Modules:
//! - [`schema`]: migrations (`PRAGMA user_version`).
//! - [`jobs`]: the persistent work queue that replaces the message broker.
//! - [`videos`], [`artists`], [`events`], [`settings`]: repositories.

pub mod artists;
pub mod db;
pub mod events;
pub mod frames;
pub mod hash_workers;
pub mod jobs;
pub mod schema;
pub mod settings;
pub mod time;
pub mod videos;

pub use db::{Db, DbError};
