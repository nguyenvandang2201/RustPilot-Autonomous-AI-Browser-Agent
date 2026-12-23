//! Test support: the fixture site server, a scripted language model and the task-suite loader.
//!
//! Used as a dev-dependency by the other crates and by the CLI's `eval` command.

pub mod fixtures;
pub mod scripted;
pub mod suite;

pub use fixtures::{FixtureServer, fixtures_dir};
pub use scripted::{RoutedProvider, ScriptedProvider};
pub use suite::{Check, Suite, SuiteTask};
