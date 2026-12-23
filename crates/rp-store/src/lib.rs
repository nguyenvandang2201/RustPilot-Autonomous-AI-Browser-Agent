//! Persistence of tasks, events, steps and artifacts (ADR-005): SQLite in WAL mode on one
//! node, PostgreSQL when several share it. File bytes go to [`Blobs`] (a folder or an S3
//! bucket) under their SHA-256; the database keeps their metadata.

mod auth;
mod blobs;
mod store;

pub use auth::{NewToken, Principal, UserRecord, sha256_hex};
pub use blobs::{Blobs, LocalBlobs, S3Blobs, S3Config};
pub use store::{Artifact, Backend, Store, StoreError};
