//! One tab: its page, element references and background watchers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use chromey::Page;
use chromey::cdp::browser_protocol::emulation::SetDeviceMetricsOverrideParams;
use chromey::cdp::browser_protocol::network::{
    EnableParams as NetworkEnableParams, EventLoadingFailed, EventLoadingFinished,
    EventRequestWillBeSent,
};
use chromey::cdp::browser_protocol::page::{
    DialogType, EventFrameNavigated, EventJavascriptDialogOpening, HandleJavaScriptDialogParams,
};
use futures::StreamExt as _;
use rp_perception::{PageTree, RefRegistry};

use crate::error::BrowserError;

/// Requests in flight. Each CDP event type comes through its own channel and task, so a
/// request can be reported finished before it is reported started: such ids are kept in
/// `ended_early` until their start arrives.
#[derive(Default)]
struct Inflight {
    open: std::collections::HashMap<String, String>,
    ended_early: std::collections::VecDeque<String>,
}

/// How many early ends are remembered.
const MAX_ENDED_EARLY: usize = 512;

impl Inflight {
    /// `redirect`: a later hop of a request already started.
    fn start(&mut self, id: &str, url: &str, redirect: bool) {
        if redirect {
            if let Some(u) = self.open.get_mut(id) {
                url.clone_into(u);
            }
            return;
        }
        if let Some(i) = self.ended_early.iter().position(|e| e == id) {
            self.ended_early.remove(i);
        } else {
            self.open.insert(id.to_owned(), url.to_owned());
        }
    }

    fn end(&mut self, id: &str) {
        if self.open.remove(id).is_none() {
            if self.ended_early.len() >= MAX_ENDED_EARLY {
                self.ended_early.pop_front();
            }
            self.ended_early.push_back(id.to_owned());
        }
    }
}

/// Pages visited remembered per session.
const MAX_VISITED: usize = 5000;

/// The pages the tabs of a session went to (main frames only).
#[derive(Debug, Clone, Default)]
pub(crate) struct Visited(Arc<std::sync::Mutex<Vec<String>>>);

impl Visited {
    pub fn push(&self, url: &str) {
        if url.is_empty() || url == "about:blank" {
            return;
        }
        if let Ok(mut v) = self.0.lock()
            && v.last().is_none_or(|last| last != url)
            && v.len() < MAX_VISITED
        {
            v.push(url.to_owned());
        }
    }

    pub fn list(&self) -> Vec<String> {
        self.0.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

/// State shared with the tab's listener tasks.
#[derive(Default)]
pub(crate) struct TabWatch {
    inflight: std::sync::Mutex<Inflight>,
    last_network: std::sync::Mutex<Option<Instant>>,
    /// Main-frame navigations so far.
    pub navigations: AtomicU64,
    /// Dialogs handled since the last call, as text for the model.
    pub dialogs: std::sync::Mutex<Vec<String>>,
}

impl TabWatch {
    pub fn inflight(&self) -> usize {
        self.inflight.lock().map_or(0, |s| s.open.len())
    }

    /// URLs of the requests in flight (for logs).
    pub fn inflight_urls(&self) -> Vec<String> {
        self.inflight
            .lock()
            .map(|s| s.open.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Time since the last request started or ended.
    pub fn network_quiet_for(&self) -> std::time::Duration {
        self.last_network
            .lock()
            .ok()
            .and_then(|t| *t)
            .map_or(std::time::Duration::MAX, |t| t.elapsed())
    }

    fn touch(&self) {
        if let Ok(mut t) = self.last_network.lock() {
            *t = Some(Instant::now());
        }
    }

    pub fn take_dialogs(&self) -> Vec<String> {
        self.dialogs
            .lock()
            .map(|mut d| std::mem::take(&mut *d))
            .unwrap_or_default()
    }
}

pub(crate) struct Tab {
    pub id: String,
    pub page: Page,
    pub target_id: String,
    pub refs: RefRegistry,
    pub tree: Option<PageTree>,
    /// `watch.navigations` when the references were last valid.
    pub refs_generation: u64,
    pub watch: Arc<TabWatch>,
    /// URL the tab was opened at (reported by `new_tab`).
    pub opened_url: String,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Tab {
    /// Wraps a page: pins the viewport and starts the network, navigation and dialog watchers.
    pub async fn attach(
        id: String,
        page: Page,
        viewport: (u32, u32),
        guard: Option<&std::sync::Arc<crate::fetch_guard::FetchGuard>>,
        visited: Visited,
    ) -> Result<Self, BrowserError> {
        page.execute(SetDeviceMetricsOverrideParams::new(
            i64::from(viewport.0),
            i64::from(viewport.1),
            1.0,
            false,
        ))
        .await?;
        page.execute(NetworkEnableParams::default()).await?;
        let watch = Arc::new(TabWatch::default());
        let mut tasks = Vec::new();
        if let Some(g) = guard {
            tasks.push(g.install(&page).await?);
        }

        let mut started = page.event_listener::<EventRequestWillBeSent>().await?;
        let w = Arc::clone(&watch);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = started.next().await {
                // data: and blob: URLs never touch the network, and Chrome does not always
                // report them finished (the icon of a date input never is).
                let url = &ev.request.url;
                if url.starts_with("data:") || url.starts_with("blob:") {
                    continue;
                }
                if let Ok(mut s) = w.inflight.lock() {
                    s.start(ev.request_id.inner(), url, ev.redirect_response.is_some());
                }
                w.touch();
            }
        }));
        let mut finished = page.event_listener::<EventLoadingFinished>().await?;
        let w = Arc::clone(&watch);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = finished.next().await {
                if let Ok(mut s) = w.inflight.lock() {
                    s.end(ev.request_id.inner());
                }
                w.touch();
            }
        }));
        let mut failed = page.event_listener::<EventLoadingFailed>().await?;
        let w = Arc::clone(&watch);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = failed.next().await {
                if let Ok(mut s) = w.inflight.lock() {
                    s.end(ev.request_id.inner());
                }
                w.touch();
            }
        }));
        let mut navigated = page.event_listener::<EventFrameNavigated>().await?;
        let w = Arc::clone(&watch);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = navigated.next().await {
                if ev.frame.parent_id.is_none() {
                    w.navigations.fetch_add(1, Ordering::SeqCst);
                    visited.push(&ev.frame.url);
                    // Requests of the old document never finish.
                    if let Ok(mut s) = w.inflight.lock() {
                        s.open.clear();
                    }
                }
            }
        }));
        let mut dialogs = page
            .event_listener::<EventJavascriptDialogOpening>()
            .await?;
        let w = Arc::clone(&watch);
        let p = page.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = dialogs.next().await {
                // alert and beforeunload are accepted; confirm and prompt are dismissed, so a page
                // cannot get a "yes" the user never gave.
                let (accept, kind) = match ev.r#type {
                    DialogType::Alert => (true, "alert"),
                    DialogType::Beforeunload => (true, "beforeunload"),
                    DialogType::Confirm => (false, "confirm"),
                    DialogType::Prompt => (false, "prompt"),
                };
                let _ = p.execute(HandleJavaScriptDialogParams::new(accept)).await;
                let verb = if accept {
                    "accepted"
                } else {
                    "dismissed (Cancel)"
                };
                let message: String = ev.message.chars().take(300).collect();
                if let Ok(mut d) = w.dialogs.lock() {
                    d.push(format!(
                        "A {kind} dialog said \"{message}\" and was {verb} automatically."
                    ));
                }
            }
        }));

        let target_id = page.target_id().inner().clone();
        Ok(Self {
            id,
            page,
            target_id,
            refs: RefRegistry::new(),
            tree: None,
            refs_generation: 0,
            watch,
            opened_url: "about:blank".to_owned(),
            tasks,
        })
    }

    /// Forgets references when the tab has navigated since they were handed out.
    pub fn sync_refs(&mut self) {
        let now = self.watch.navigations.load(Ordering::SeqCst);
        if now != self.refs_generation {
            self.refs.reset();
            self.tree = None;
            self.refs_generation = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Inflight;

    #[test]
    fn requests_finished_before_they_started_are_not_left_open() {
        let mut f = Inflight::default();
        f.start("1", "http://a/", false);
        f.end("1");
        assert!(f.open.is_empty());
        // The end comes first.
        f.end("2");
        f.start("2", "http://b/", false);
        assert!(f.open.is_empty());
        // A redirect in order…
        f.start("3", "http://c/", false);
        f.start("3", "http://c/next", true);
        assert_eq!(f.open.get("3").map(String::as_str), Some("http://c/next"));
        f.end("3");
        // …and with its end first.
        f.end("4");
        f.start("4", "http://d/", false);
        f.start("4", "http://d/next", true);
        assert!(f.open.is_empty());
        for i in 0..2000 {
            f.end(&format!("x{i}"));
        }
        assert!(f.ended_early.len() <= super::MAX_ENDED_EARLY);
    }
}
