//! Chrome driver and executor for the browser toolset (CDP through `chromey`, ADR-001).
//!
//! - [`Browser`] launches Chrome with a throwaway profile.
//! - [`Session`] is one isolated `BrowserContext` with its tabs. It runs the members of
//!   `browser_toolset_20260801`: perception (`read_page`, `find`), input with actionability
//!   checks, auto-wait, tabs, dialogs, downloads and the policy gate.
//!
//! Every `use chromey::...` stays inside this crate.

mod capture;
mod downloads;
mod error;
mod input;
mod js;
mod launch;
mod live;
mod session;
mod tab;
mod wait;

pub use downloads::{DownloadLimits, is_executable};
pub use error::BrowserError;
pub use launch::{Browser, ChromeConfig, chrome_candidates, find_chrome};
pub use live::{LiveFrame, LiveView, Mark};
pub use session::{
    ApprovalNote, BatchReport, Session, SessionFeatures, SessionOptions, VisionMode,
};
