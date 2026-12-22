//! Persistence of tasks, events, steps and artifacts: SQLite in WAL mode for now
//! (ADR-005). Files go to a content-addressed folder; the database keeps their metadata.

mod store;

pub use store::{Artifact, Store, StoreError};
