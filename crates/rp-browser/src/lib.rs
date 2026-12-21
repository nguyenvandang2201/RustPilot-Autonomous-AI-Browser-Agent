//! Chrome driver and executor for the browser toolset (CDP through `chromey`, ADR-001).
//!
//! - [`Browser`] launches Chrome with a throwaway profile.
//! - [`Session`] is one isolated `BrowserContext` with its tabs. It runs the members of
//!   `browser_toolset_20260801`: perception (`read_page`, `find`), input with actionability
//!   checks, auto-wait, tabs, dialogs, downloads and the policy gate.
//!
//! Every `use chromey::...` stays inside this crate.

mod capture;
mod error;
mod input;
mod js;
mod launch;
mod session;
mod tab;
mod wait;

pub use error::BrowserError;
pub use launch::{Browser, ChromeConfig, find_chrome};
pub use session::{ApprovalNote, BatchReport, Session, SessionOptions};
