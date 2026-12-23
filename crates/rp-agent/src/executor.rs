//! What the agent needs from the browser, so the loop can be tested without Chrome.

use async_trait::async_trait;
use rp_browser::{BatchReport, Lease, Session};
use rp_core::ToolCall;

#[async_trait]
pub trait Executor: Send + Sync {
    /// Runs browser member calls in order with the halt rule.
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport;
    /// URL and title of the active tab.
    async fn page(&self) -> Option<(String, String)>;
    /// A JPEG of the active tab for the trace.
    async fn screenshot(&self) -> Option<Vec<u8>>;
    /// A number that changes when the active page's content changes (loop detection);
    /// `None` when it cannot be known.
    async fn fingerprint(&self) -> Option<u64>;
    /// The user drove the browser: element references and cached pages are stale.
    async fn after_takeover(&mut self) {}
    /// Every page the browser went to during the run, in order (secrets masked).
    async fn visited(&self) -> Vec<String> {
        Vec::new()
    }
    /// URL and title of the active tab in the form [`Self::visited`] uses, for citing it.
    async fn source_page(&self) -> Option<(String, String)> {
        self.page().await
    }
}

#[async_trait]
impl Executor for Session {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        Session::run_batch(self, calls).await
    }

    async fn page(&self) -> Option<(String, String)> {
        self.active_page().await
    }

    async fn screenshot(&self) -> Option<Vec<u8>> {
        self.trace_screenshot().await
    }

    async fn fingerprint(&self) -> Option<u64> {
        Session::fingerprint(self).await
    }

    async fn after_takeover(&mut self) {
        Session::after_takeover(self);
    }

    async fn visited(&self) -> Vec<String> {
        Session::visited(self)
    }

    async fn source_page(&self) -> Option<(String, String)> {
        self.active_page_safe().await
    }
}

/// A pooled session runs like any other.
#[async_trait]
impl Executor for Lease {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        Session::run_batch(self, calls).await
    }

    async fn page(&self) -> Option<(String, String)> {
        self.active_page().await
    }

    async fn screenshot(&self) -> Option<Vec<u8>> {
        self.trace_screenshot().await
    }

    async fn fingerprint(&self) -> Option<u64> {
        Session::fingerprint(self).await
    }

    async fn after_takeover(&mut self) {
        Session::after_takeover(self);
    }

    async fn visited(&self) -> Vec<String> {
        Session::visited(self)
    }

    async fn source_page(&self) -> Option<(String, String)> {
        self.active_page_safe().await
    }
}

/// A boxed browser is a browser.
#[async_trait]
impl Executor for Box<dyn Executor> {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        (**self).run_batch(calls).await
    }
    async fn page(&self) -> Option<(String, String)> {
        (**self).page().await
    }
    async fn screenshot(&self) -> Option<Vec<u8>> {
        (**self).screenshot().await
    }
    async fn fingerprint(&self) -> Option<u64> {
        (**self).fingerprint().await
    }
    async fn after_takeover(&mut self) {
        (**self).after_takeover().await;
    }
    async fn visited(&self) -> Vec<String> {
        (**self).visited().await
    }
    async fn source_page(&self) -> Option<(String, String)> {
        (**self).source_page().await
    }
}
