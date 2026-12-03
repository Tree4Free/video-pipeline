//! vp-catalog als Bibliothek: Datenzugriffsschicht, HTTP-API und Server (später Projektion).
//!
//! Siehe docs/design-doc.md Abschnitt 8 und 9.

pub mod api;
pub mod backup;
pub mod db;
pub mod encode_rules;
pub mod live;
pub mod logs;
pub mod naming;
pub mod progress;
pub mod projection;
pub mod queries;
pub mod replay;
pub mod server;
pub mod settings;
pub mod thumbnails;
pub mod watchdog;
