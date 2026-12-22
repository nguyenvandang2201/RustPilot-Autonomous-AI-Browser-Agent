//! Persistence of tasks, events, steps and artifacts: SQLite in WAL mode for now
//! (ADR-005). Files go to a content-addressed folder; the database keeps their metadata.

mod auth;
mod store;

pub use auth::{NewToken, Principal, UserRecord, sha256_hex};
pub use store::{Artifact, Store, StoreError};
