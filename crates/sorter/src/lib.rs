//! vp-sorter als Bibliothek.
//!
//! Das Modul [`naming`] ist reine Logik ohne I/O und wird auch vom Catalog
//! (Live-Test der Namensregeln in der UI) verwendet. Das Modul [`library`] legt
//! verifizierte Ergebnisse in der Bibliothek ab (ohne NATS, Events über einen Emitter).

pub mod naming;

pub mod library;
pub mod prerun;
pub mod remux;
pub mod resort;

pub mod artists_cache;
pub mod cli;
pub mod emit;
pub mod service;
pub mod trash;
