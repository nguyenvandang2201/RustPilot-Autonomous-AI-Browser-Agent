//! Web UI (Leptos, compiled to WASM): Dashboard, New task, Task detail (live view,
//! timeline, controls, approvals) and History. It talks to `rp-server` through REST
//! (`/api/v1`) and the WebSocket `/ws`, with the types of `rp-protocol`.

pub mod view;

#[cfg(target_arch = "wasm32")]
mod api;
#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod components;
#[cfg(target_arch = "wasm32")]
mod pages;
#[cfg(target_arch = "wasm32")]
mod socket;

#[cfg(target_arch = "wasm32")]
pub use app::App;
