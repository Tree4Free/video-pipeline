//! Sorting of unique videos into the library.
//!
//! - [`naming`]: artist and title from the file name (pure logic).
//! - [`remux`]: lossless remux to MP4 before a video is filed.
//! - [`service`]: the sort job.
//! - [`settings`]: sorter settings stored in the catalog.

pub mod import;
pub mod naming;
pub mod remux;
pub mod service;
pub mod settings;

pub use service::{SortOutcome, Sorter};
