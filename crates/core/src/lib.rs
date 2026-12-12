//! Append-only document store engine.
//!
//! Design contract:
//! - one file per database, append-only framed log (length + CRC32 + payload)
//! - documents are immutable once written; updates append a new record (`last write wins`)
//! - compaction rewrites only live documents, so the log stays proportional to live data
//! - single writer / many readers: reads take a shared lock, mutations take an exclusive one
//! - documents use a compact representation with interned field names (see [`value`])

pub mod crc32;
pub mod db;
pub mod error;
pub mod index;
pub mod lockfile;
pub mod logio;
pub mod query;
pub mod value;

pub use db::{Database, Stats, StorageMode, TableInfo, UpdateTarget};
pub use error::{Error, Result};
pub use logio::SyncMode;
pub use value::{Interner, NumKey, Obj, Value};
