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

/// State shared with the tab's listener tasks.
#[derive(Default)]
pub(crate) struct TabWatch {
    /// Requests in flight: id → URL.
    inflight: std::sync::Mutex<std::collections::HashMap<String, String>>,
    last_network: std::sync::Mutex<Option<Instant>>,
    /// Main-frame navigations so far.
    pub navigations: AtomicU64,
    /// Dialogs handled since the last call, as text for the model.
    pub dialogs: std::sync::Mutex<Vec<String>>,
}

impl TabWatch {
    pub fn inflight(&self) -> usize {
        self.inflight.lock().map_or(0, |s| s.len())
    }

    /// URLs of the requests in flight (for logs).
    pub fn inflight_urls(&self) -> Vec<String> {
        self.inflight
            .lock()
            .map(|s| s.values().cloned().collect())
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
                    s.insert(ev.request_id.inner().clone(), url.clone());
                }
                w.touch();
            }
        }));
        let mut finished = page.event_listener::<EventLoadingFinished>().await?;
        let w = Arc::clone(&watch);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = finished.next().await {
                if let Ok(mut s) = w.inflight.lock() {
                    s.remove(ev.request_id.inner());
                }
                w.touch();
            }
        }));
        let mut failed = page.event_listener::<EventLoadingFailed>().await?;
        let w = Arc::clone(&watch);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = failed.next().await {
                if let Ok(mut s) = w.inflight.lock() {
                    s.remove(ev.request_id.inner());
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
                    // Requests of the old document never finish.
                    if let Ok(mut s) = w.inflight.lock() {
                        s.clear();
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
