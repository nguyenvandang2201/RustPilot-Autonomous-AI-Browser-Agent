//! Pieces shared by the pages.

mod approval_card;
mod live_view;
mod research;
mod task_row;
mod timeline;

pub use approval_card::ApprovalCard;
pub use live_view::{LiveView, ScreenshotView};
pub use research::{ResearchPanel, merge_findings};
pub use task_row::{StateBadge, TaskRow};
pub use timeline::Timeline;

/// Milliseconds since the Unix epoch, now.
pub fn now_ms() -> u64 {
    let ms = js_sys::Date::now();
    if ms.is_finite() && ms > 0.0 {
        ms as u64
    } else {
        0
    }
}

/// A local date and time for an epoch time in milliseconds.
pub fn clock(ms: u64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
    String::from(d.to_locale_string("default", &wasm_bindgen::JsValue::UNDEFINED))
}
