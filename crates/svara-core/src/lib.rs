//! Pure-Rust music library core for Svara.
//!
//! No Android or C dependencies are required for this crate: play counts live in a
//! `redb` (100% Rust) ACID database, and exported SQLite databases are read with our
//! own read-only SQLite page parser.

pub mod adblock;
pub mod backup_unpack;
pub mod error;
pub mod importers;
pub mod matcher;
pub mod ranking;
pub mod scanner;
pub mod sqlite_reader;
pub mod store;
pub mod tags;
pub mod types;

pub use error::{CoreError, CoreResult};
pub use store::Store;
pub use types::*;
