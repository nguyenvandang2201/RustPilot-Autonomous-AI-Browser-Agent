//! Chrome driver and executor for the browser toolset (CDP through `chromey`, ADR-001).
//!
//! - [`Browser`] launches Chrome with a throwaway profile.
//! - [`BrowserPool`] keeps Chrome processes warm and leases a fresh session per task.
//! - [`Session`] is one isolated `BrowserContext` with its tabs. It runs the members of
//!   `browser_toolset_20260801`: perception (`read_page`, `find`), input with actionability
//!   checks, auto-wait, tabs, dialogs, downloads and the policy gate.
//!
//! Every `use chromey::...` stays inside this crate.

mod capture;
mod downloads;
mod error;
mod fetch_guard;
mod input;
mod js;
mod launch;
mod live;
mod pool;
mod procmem;
mod session;
mod tab;
mod takeover;
mod wait;

pub use downloads::{DownloadLimits, is_executable};
pub use error::BrowserError;
pub use fetch_guard::{Resolver, StaticResolver, SystemResolver};
pub use launch::{Browser, ChromeConfig, chrome_candidates, find_chrome};
pub use live::{LiveFrame, LiveView, Mark};
pub use pool::{BrowserPool, Lease, PoolConfig, PoolStats};
pub use procmem::process_memory_mb;
pub use session::{
    ApprovalNote, BatchReport, InjectionNote, OriginStorage, Session, SessionFeatures,
    SessionOptions, SessionSnapshot, VisionMode,
};
pub use takeover::TakeoverHandle;

/// Log directives that keep the DevTools traffic out of the logs. At debug and trace level
/// the CDP client and its WebSocket log every message, and those carry what is typed
/// (secrets included) and what pages contain. Add them after the user's own filter.
pub const QUIET_CDP_LOGS: [&str; 3] =
    ["chromey=info", "tungstenite=info", "tokio_tungstenite=info"];
