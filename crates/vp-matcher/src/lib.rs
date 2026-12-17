//! Duplicate detection.
//!
//! - [`index`]: binary FAISS index over all frame hashes, with tombstones.
//! - [`matcher`]: candidate search and the full vPDQ comparison.
//! - [`service`]: builds the index from the catalog and runs the match job, one video at a
//!   time.
//! - [`settings`]: thresholds and index type stored in the catalog.

pub mod index;
pub mod matcher;
pub mod service;
pub mod settings;

pub use index::IndexSpec;
pub use matcher::{Match, Matcher, Thresholds};
pub use service::{MatchService, Outcome};
pub use settings::MatchSettings;
