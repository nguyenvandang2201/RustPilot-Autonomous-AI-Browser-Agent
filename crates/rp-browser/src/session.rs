//! A session (one isolated `BrowserContext`) and the executor of the browser toolset.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use chromey::Page;
use chromey::cdp::browser_protocol::browser::{
    BrowserContextId, EventDownloadProgress, EventDownloadWillBegin, SetDownloadBehaviorBehavior,
    SetDownloadBehaviorParams,
};
use chromey::cdp::browser_protocol::dom::{
    BackendNodeId, GetBoxModelParams, GetNodeForLocationParams, ResolveNodeParams,
    ScrollIntoViewIfNeededParams,
};
use chromey::cdp::browser_protocol::input::{
    DispatchKeyEventParams, DispatchKeyEventType, DispatchMouseEventParams, DispatchMouseEventType,
    InsertTextParams, MouseButton,
};
use chromey::cdp::browser_protocol::page::{
    BringToFrontParams, CaptureScreenshotFormat, CaptureScreenshotParams, ReloadParams,
    Viewport as ClipViewport,
};
use chromey::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams, GetTargetsParams, TargetId,
};
use chromey::cdp::js_protocol::runtime::{CallArgument, CallFunctionOnParams, EvaluateParams};
use chromey::error::CdpError;
use rp_core::{
    ActionContext, ApprovalRequest, Approver, BrowserAction, BrowserState, ContentBlock, Decision,
    ElementInfo, Invocation, Policy, RiskLevel, ScrollDirection, SemanticFind, StateChange,
    TabEntry, Target, ToolCall, ToolOutcome,
};
use rp_perception::{ImageScale, PageDigest, PageTree, ReadOptions, som};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::downloads::{DownloadLimits, DownloadLog, Watcher};
use crate::error::BrowserError;
use crate::live::{Live, LiveView, Mark};
use crate::tab::Tab;
use crate::{capture, input, js, wait};

const GET_PAGE_TEXT_CHARS: usize = 50_000;
const NAVIGATION_TIMEOUT: Duration = Duration::from_secs(30);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const SCREENSHOT_QUALITY: u8 = 75;
/// Characters of the element list the semantic `find` sends to its model.
const FIND_CANDIDATE_CHARS: usize = 30_000;
/// Elements listed per kind in a page-change report.
const DIFF_ITEMS: usize = 12;

/// How screenshots are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VisionMode {
    /// Screenshots when the model asks for them.
    #[default]
    Auto,
    /// Also a screenshot after every action that changes the page.
    Always,
    /// No screenshots (models without vision): `screenshot` and `zoom` return an error.
    Never,
}

/// Optional behaviour of a session.
#[derive(Clone, Default)]
pub struct SessionFeatures {
    pub vision: VisionMode,
    /// Numbered boxes over interactive elements on screenshots (box N is `ref_N`).
    pub set_of_mark: bool,
    /// After an action, list what changed since the page was last read.
    pub page_diff: bool,
    /// A model behind `find`; word matching when `None` or when it fails.
    pub finder: Option<Arc<dyn SemanticFind>>,
    pub downloads: DownloadLimits,
}

/// What a session needs from the rest of RustPilot.
pub struct SessionOptions {
    pub policy: Arc<dyn Policy>,
    pub approver: Arc<dyn Approver>,
    /// Downloads land here (a quarantine folder, never the user's Downloads).
    pub download_dir: PathBuf,
    pub features: SessionFeatures,
}

/// An approval the executor asked for during a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalNote {
    pub call_id: String,
    pub reason: String,
    pub risk: RiskLevel,
    pub approved: bool,
}

/// The results of one batch of calls.
#[derive(Debug, Clone, Default)]
pub struct BatchReport {
    /// One outcome per call, in order.
    pub outcomes: Vec<ToolOutcome>,
    pub approvals: Vec<ApprovalNote>,
    /// Set when Chrome crashed during the batch.
    pub crashed: Option<String>,
}

pub(crate) async fn browser_alive(browser: &Mutex<chromey::Browser>, alive: &AtomicBool) -> bool {
    if !alive.load(Ordering::SeqCst) {
        return false;
    }
    let mut b = browser.lock().await;
    !matches!(b.try_wait(), Ok(Some(_)))
}

pub struct Session {
    browser: Arc<Mutex<chromey::Browser>>,
    alive: Arc<AtomicBool>,
    context: BrowserContextId,
    viewport: (u32, u32),
    tabs: Vec<Tab>,
    active: Option<usize>,
    next_tab: u32,
    opts: SessionOptions,
    downloads: Arc<std::sync::Mutex<DownloadLog>>,
    frames: Arc<std::sync::Mutex<HashSet<String>>>,
    /// How the last screenshot relates to CSS pixels; coordinates from the model are scaled back.
    scale: ImageScale,
    download_task: tokio::task::JoinHandle<()>,
    /// Set once someone asked for the live view.
    live: Option<Live>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.download_task.abort();
    }
}

type Exec<T> = Result<T, BrowserError>;

/// Runs a browser-level command with a time limit. chromey only limits page-level commands.
async fn bounded<T>(command: impl Future<Output = Result<T, CdpError>>) -> Exec<T> {
    match tokio::time::timeout(COMMAND_TIMEOUT, command).await {
        Ok(r) => r.map_err(BrowserError::from),
        Err(_) => Err(BrowserError::Cdp(format!(
            "Chrome did not answer within {} seconds",
            COMMAND_TIMEOUT.as_secs()
        ))),
    }
}

fn action_err(msg: impl Into<String>) -> BrowserError {
    BrowserError::Action(msg.into())
}

fn stale(reference: &str) -> BrowserError {
    action_err(format!(
        "Error: {reference} is stale or not found on the current page. Re-read the page to get fresh references."
    ))
}

/// Removes control characters and caps the length, as the `browser_state` limits require.
pub(crate) fn clean(text: &str) -> String {
    let t: String = text
        .chars()
        .map(|c| {
            if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
                ' '
            } else {
                c
            }
        })
        .take(4096)
        .collect();
    t.trim().to_owned()
}

impl Session {
    pub(crate) async fn open(
        browser: Arc<Mutex<chromey::Browser>>,
        alive: Arc<AtomicBool>,
        viewport: (u32, u32),
        opts: SessionOptions,
    ) -> Exec<Self> {
        std::fs::create_dir_all(&opts.download_dir)
            .map_err(|e| BrowserError::Launch(format!("creating the download folder: {e}")))?;
        let (context, begin_rx, progress_rx) = {
            let mut b = browser.lock().await;
            let context =
                bounded(b.create_browser_context(CreateBrowserContextParams::default())).await?;
            let mut dl = SetDownloadBehaviorParams::new(SetDownloadBehaviorBehavior::AllowAndName);
            dl.browser_context_id = Some(context.clone());
            dl.download_path = Some(opts.download_dir.display().to_string());
            dl.events_enabled = Some(true);
            bounded(b.execute(dl)).await?;
            let begin = bounded(b.event_listener::<EventDownloadWillBegin>()).await?;
            let progress = bounded(b.event_listener::<EventDownloadProgress>()).await?;
            (context, begin, progress)
        };
        let downloads: Arc<std::sync::Mutex<DownloadLog>> = Arc::default();
        let frames: Arc<std::sync::Mutex<HashSet<String>>> = Arc::default();
        let watcher = Watcher {
            browser: Arc::clone(&browser),
            context: context.clone(),
            dir: opts.download_dir.clone(),
            limits: opts.features.downloads,
            frames: Arc::clone(&frames),
            log: Arc::clone(&downloads),
        };
        let download_task = tokio::spawn(watcher.run(begin_rx, progress_rx));
        let mut session = Self {
            browser,
            alive,
            context,
            viewport,
            tabs: Vec::new(),
            active: None,
            next_tab: 0,
            opts,
            downloads,
            frames,
            scale: ImageScale::IDENTITY,
            download_task,
            live: None,
        };
        session.open_tab("about:blank").await?;
        Ok(session)
    }

    async fn open_tab(&mut self, url: &str) -> Exec<String> {
        let mut params = CreateTargetParams::new(url);
        params.browser_context_id = Some(self.context.clone());
        let page = {
            let b = self.browser.lock().await;
            bounded(b.new_page(params)).await?
        };
        self.adopt(page, url).await
    }

    async fn adopt(&mut self, page: Page, url: &str) -> Exec<String> {
        self.next_tab += 1;
        let id = format!("tab-{}", self.next_tab);
        let mut tab = Tab::attach(id.clone(), page, self.viewport).await?;
        tab.opened_url = url.to_owned();
        if let Ok(mut f) = self.frames.lock() {
            f.insert(tab.target_id.clone());
        }
        self.tabs.push(tab);
        self.active = Some(self.tabs.len() - 1);
        Ok(id)
    }

    fn tab_index(&self, tab_id: Option<&str>) -> Exec<usize> {
        match tab_id {
            Some(id) => self.tabs.iter().position(|t| t.id == id).ok_or_else(|| {
                action_err(format!(
                    "Error: no open tab has the id {id}. Use list_tabs."
                ))
            }),
            None => self
                .active
                .ok_or_else(|| action_err("Error: no tab is open. Use new_tab first.")),
        }
    }

    /// The open tabs, for `browser_state`.
    pub async fn tab_entries(&self) -> Vec<TabEntry> {
        let mut out = Vec::with_capacity(self.tabs.len());
        for (i, t) in self.tabs.iter().enumerate() {
            let url = t.page.url().await.ok().flatten().unwrap_or_default();
            let title = t.page.get_title().await.ok().flatten().unwrap_or_default();
            out.push(TabEntry {
                tab_id: t.id.clone(),
                title: clean(&title),
                url: clean(&url),
                active: self.active == Some(i),
            });
        }
        out
    }

    /// URL and title of the active tab.
    pub async fn active_page(&self) -> Option<(String, String)> {
        let t = self.tabs.get(self.active?)?;
        let url = t.page.url().await.ok().flatten().unwrap_or_default();
        let title = t.page.get_title().await.ok().flatten().unwrap_or_default();
        Some((url, title))
    }

    /// A JPEG of the active tab's viewport (for the trace).
    pub async fn trace_screenshot(&self) -> Option<Vec<u8>> {
        let t = self.tabs.get(self.active?)?;
        let params = chromey::page::ScreenshotParams::builder()
            .format(CaptureScreenshotFormat::Jpeg)
            .quality(60)
            .build();
        t.page.screenshot(params).await.ok()
    }

    /// `textContent` of the first element matching `selector` in the active tab (task checks).
    pub async fn text_of(&self, selector: &str) -> Option<String> {
        let t = self.tabs.get(self.active?)?;
        let expr = format!(
            "(() => {{ const e = document.querySelector({}); return e ? e.textContent.trim() : null; }})()",
            serde_json::to_string(selector).ok()?
        );
        t.page
            .evaluate_expression(EvaluateParams::new(expr))
            .await
            .ok()?
            .into_value::<Option<String>>()
            .ok()?
    }

    /// A hash of what the active tab shows: URL, title, scroll position, text and form values.
    /// It changes when an action has a visible effect (loop detection).
    pub async fn fingerprint(&self) -> Option<u64> {
        let t = self.tabs.get(self.active?)?;
        t.page
            .evaluate_expression(EvaluateParams::new(js::FINGERPRINT))
            .await
            .ok()?
            .into_value::<u64>()
            .ok()
    }

    /// Starts the live view (a screencast of whichever tab is active) and returns a viewer.
    /// Further calls return more viewers of the same stream.
    pub async fn live_view(&mut self) -> LiveView {
        let live = self.live.get_or_insert_with(Live::new);
        let view = live.view();
        self.follow_active_tab().await;
        view
    }

    async fn follow_active_tab(&mut self) {
        let (Some(live), Some(tab)) = (
            self.live.as_mut(),
            self.active.and_then(|i| self.tabs.get(i)),
        ) else {
            return;
        };
        if let Err(e) = live.follow(&tab.target_id, &tab.page).await {
            tracing::debug!("could not start the screencast: {e}");
        }
    }

    /// Shows where the next action lands on the live view.
    fn mark(&self, rect: rp_perception::Rect) {
        if let Some(live) = &self.live {
            live.mark(Some(Mark {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
                viewport_width: f64::from(self.viewport.0),
                viewport_height: f64::from(self.viewport.1),
            }));
        }
    }

    fn mark_point(&self, (x, y): (f64, f64)) {
        self.mark(rp_perception::Rect {
            x: x - 12.0,
            y: y - 12.0,
            width: 24.0,
            height: 24.0,
        });
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Whether Chrome is still running.
    pub async fn browser_alive(&self) -> bool {
        browser_alive(&self.browser, &self.alive).await
    }

    /// Closes the tabs and the browser context.
    pub async fn close(mut self) {
        if let Some(mut live) = self.live.take() {
            live.stop().await;
        }
        for t in self.tabs.drain(..) {
            let _ = bounded(t.page.clone().close()).await;
        }
        let ctx = self.context.clone();
        let b = self.browser.lock().await;
        let _ = bounded(b.dispose_browser_context(ctx)).await;
    }

    /// Runs a batch in order and stops at the first failure: later calls get the halt text.
    pub async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let mut report = BatchReport::default();
        let mut failed = false;
        for call in calls {
            if failed {
                report.outcomes.push(ToolOutcome::not_executed(call));
                continue;
            }
            let outcome = self.execute(call, &mut report.approvals).await;
            if outcome.is_error {
                failed = true;
                if !self.browser_alive().await {
                    report.crashed = Some(outcome.joined_text());
                }
            }
            report.outcomes.push(outcome);
        }
        report
    }

    /// Runs one browser member call.
    pub async fn execute(
        &mut self,
        call: &ToolCall,
        approvals: &mut Vec<ApprovalNote>,
    ) -> ToolOutcome {
        let mut inv = match Invocation::parse(&call.name, &call.input) {
            Ok(i) => i,
            Err(e) => return ToolOutcome::error(call, format!("Error: {e}")),
        };
        if !self.scale.is_identity() {
            // The model gives coordinates in the pixels of the scaled-down screenshot.
            let scale = self.scale;
            inv.action.map_coordinates(|x, y| {
                let (cx, cy) = scale.to_css(x as f64, y as f64);
                (cx.round() as i64, cy.round() as i64)
            });
        }
        let before = self.tab_entries().await;
        if let Some(live) = &self.live {
            live.mark(None);
        }
        let result = self.run(call, &inv, approvals).await;
        // The action may have opened, closed or switched tabs.
        self.follow_active_tab().await;
        match result {
            Ok(mut content) => {
                let log = self
                    .downloads
                    .lock()
                    .map(|mut d| std::mem::take(&mut *d))
                    .unwrap_or_default();
                let mut changes: Vec<StateChange> = log.changes;
                for note in log.notes {
                    content.blocks.push(ContentBlock::Text { text: note });
                }
                if let Some((opened, _)) = content.opened.take() {
                    changes.insert(0, StateChange::TabOpened { tab_id: opened });
                }
                let after = self.tab_entries().await;
                let tab_member = matches!(
                    inv.action,
                    BrowserAction::NewTab
                        | BrowserAction::ListTabs
                        | BrowserAction::SwitchTab { .. }
                        | BrowserAction::CloseTab { .. }
                );
                let state = (tab_member || after != before || !changes.is_empty()).then_some(
                    BrowserState {
                        tabs: after,
                        state_changes: changes,
                    },
                );
                ToolOutcome {
                    call_id: call.id.clone(),
                    toolset: call.toolset.clone(),
                    is_error: false,
                    content: content.blocks,
                    browser_state: state,
                }
            }
            Err(e) => ToolOutcome::error(call, e.for_model()),
        }
    }

    async fn run(
        &mut self,
        call: &ToolCall,
        inv: &Invocation,
        approvals: &mut Vec<ApprovalNote>,
    ) -> Exec<Output> {
        let action = &inv.action;
        match action {
            BrowserAction::NewTab => {
                let id = self.open_tab("about:blank").await?;
                return Ok(Output {
                    blocks: Vec::new(),
                    opened: Some((id, "about:blank".into())),
                });
            }
            BrowserAction::ListTabs => return Ok(Output::default()),
            BrowserAction::SwitchTab { tab_id } => {
                let i = self.tab_index(Some(tab_id))?;
                self.tabs[i]
                    .page
                    .execute(BringToFrontParams::default())
                    .await?;
                self.active = Some(i);
                return Ok(Output::default());
            }
            BrowserAction::CloseTab { tab_id } => {
                let i = self.tab_index(Some(tab_id))?;
                let tab = self.tabs.remove(i);
                let _ = tab.page.clone().close().await;
                self.active = match self.active {
                    _ if self.tabs.is_empty() => None,
                    Some(a) if a == i => Some(self.tabs.len() - 1),
                    Some(a) if a > i => Some(a - 1),
                    other => other,
                };
                return Ok(Output::default());
            }
            BrowserAction::Wait { duration } => {
                let secs = duration.clamp(0.0, 30.0);
                tokio::time::sleep(Duration::from_secs_f64(secs)).await;
                return Ok(Output::text(format!("Waited {secs} seconds.")));
            }
            _ => {}
        }

        let ti = self.tab_index(inv.tab_id.as_deref())?;
        if inv.tab_id.is_some() && self.active != Some(ti) {
            self.tabs[ti]
                .page
                .execute(BringToFrontParams::default())
                .await?;
            self.active = Some(ti);
        }
        self.tabs[ti].sync_refs();

        // Policy gate before anything that can change the page.
        if let BrowserAction::Navigate { url } = action {
            if let Decision::Deny { reason } = self.opts.policy.check_url(url) {
                return Err(action_err(format!(
                    "Error: navigation to {url} is blocked: {reason}"
                )));
            }
        } else if action.mutates_page() {
            let element = self.element_for_policy(ti, action).await;
            self.gate(call, ti, action, element.as_ref(), approvals)
                .await?;
        }

        let nav_before = self.tabs[ti].watch.navigations.load(Ordering::SeqCst);
        let tabs_before: HashSet<String> = self.tabs.iter().map(|t| t.target_id.clone()).collect();
        let digest_before = (self.opts.features.page_diff
            && action.mutates_page()
            && !matches!(action, BrowserAction::Navigate { .. }))
        .then(|| self.tabs[ti].tree.as_ref().map(PageDigest::of))
        .flatten();
        let mut out = self.perform(ti, action).await?;
        // Some members tolerate failed commands; a dead browser is never tolerable.
        if !self.browser_alive().await {
            return Err(BrowserError::Crashed("Chrome is no longer running".into()));
        }

        if action.mutates_page() {
            wait::settle(&self.tabs[ti], nav_before, &self.alive).await;
            if let Some(opened) = self.adopt_popups(&tabs_before).await {
                out.opened = Some(opened);
            }
            self.enforce_url_policy().await?;
        }
        let ai = self.active.unwrap_or(ti);
        let same_page =
            ai == ti && self.tabs[ti].watch.navigations.load(Ordering::SeqCst) == nav_before;
        if let Some(before) = digest_before.filter(|_| same_page) {
            match self.capture_tree(ti).await {
                Ok(tree) => {
                    let diff = rp_perception::diff::diff(&before, &PageDigest::of(&tree));
                    if let Some(text) = diff.render(DIFF_ITEMS) {
                        out.blocks.push(ContentBlock::Text { text });
                    }
                    self.tabs[ti].tree = Some(tree);
                }
                Err(e) => tracing::debug!("page diff skipped: {e}"),
            }
        }
        if self.opts.features.vision == VisionMode::Always
            && action.mutates_page()
            && let Some(tab) = self.active
        {
            match self
                .screenshot_blocks(tab, self.opts.features.set_of_mark)
                .await
            {
                Ok(blocks) => out.blocks.extend(blocks),
                Err(e) => tracing::debug!("screenshot after the action failed: {e}"),
            }
        }
        if let Some(tab) = self.tabs.get(ai) {
            let dialogs = tab.watch.take_dialogs();
            if !dialogs.is_empty() {
                out.blocks.push(ContentBlock::Text {
                    text: dialogs.join("\n"),
                });
            }
        }
        Ok(out)
    }

    async fn gate(
        &self,
        call: &ToolCall,
        ti: usize,
        action: &BrowserAction,
        element: Option<&ElementInfo>,
        approvals: &mut Vec<ApprovalNote>,
    ) -> Exec<()> {
        let page_url = self.tabs[ti]
            .page
            .url()
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        let decision = self.opts.policy.check_action(&ActionContext {
            action,
            page_url: &page_url,
            element,
        });
        match decision {
            Decision::Allow => Ok(()),
            Decision::Deny { reason } => Err(action_err(format!(
                "Error: this action is blocked by policy: {reason}"
            ))),
            Decision::RequireApproval { reason, risk } => {
                let what = element.map_or_else(String::new, |e| format!(" on \"{}\"", e.name));
                let request = ApprovalRequest {
                    summary: format!("{}{what}", action.member()),
                    reason: reason.clone(),
                    risk,
                    page_url,
                };
                let approved = self.opts.approver.approve(&request).await;
                approvals.push(ApprovalNote {
                    call_id: call.id.clone(),
                    reason: reason.clone(),
                    risk,
                    approved,
                });
                if approved {
                    Ok(())
                } else {
                    Err(action_err(format!(
                        "Error: the user did not approve this action ({reason}). Do not try it again another way; \
                         explain what you would have done in your answer."
                    )))
                }
            }
        }
    }

    /// The element an action targets, or the focused one for keyboard input.
    async fn element_for_policy(
        &mut self,
        ti: usize,
        action: &BrowserAction,
    ) -> Option<ElementInfo> {
        let target = match action {
            BrowserAction::LeftClick { target, .. }
            | BrowserAction::RightClick { target, .. }
            | BrowserAction::MiddleClick { target, .. }
            | BrowserAction::DoubleClick { target, .. }
            | BrowserAction::TripleClick { target, .. }
            | BrowserAction::FormInput { target, .. }
            | BrowserAction::LeftMouseUp { target }
            | BrowserAction::LeftClickDrag { target, .. } => target.clone(),
            BrowserAction::Type { .. }
            | BrowserAction::Key { .. }
            | BrowserAction::HoldKey { .. } => {
                let page = &self.tabs[ti].page;
                let r = page
                    .evaluate_expression(EvaluateParams::new(js::ACTIVE_ELEMENT))
                    .await
                    .ok()?;
                let text: Option<String> = r.into_value().ok()?;
                return parse_info(&text?);
            }
            _ => return None,
        };
        let backend = match &target {
            Target::Ref { reference } => self.tabs[ti].refs.resolve(reference)?,
            Target::Coordinate { x, y } => self.hit_test(ti, *x as f64, *y as f64).await.ok()?,
        };
        self.describe(ti, backend).await
    }

    async fn describe(&self, ti: usize, backend: i64) -> Option<ElementInfo> {
        let object = self.object_for(ti, backend).await.ok()?;
        let v = self
            .call_on(ti, &object, js::DESCRIBE, Vec::new())
            .await
            .ok()?;
        parse_info(v.as_str()?)
    }

    // ---- CDP helpers -------------------------------------------------------------------

    fn page(&self, ti: usize) -> &Page {
        &self.tabs[ti].page
    }

    async fn object_for(&self, ti: usize, backend: i64) -> Exec<String> {
        let p = ResolveNodeParams {
            backend_node_id: Some(BackendNodeId::new(backend)),
            ..Default::default()
        };
        let r = self.page(ti).execute(p).await?;
        r.result
            .object
            .object_id
            .map(|id| id.inner().clone())
            .ok_or_else(|| BrowserError::Cdp("the node has no JavaScript object".into()))
    }

    async fn call_on(
        &self,
        ti: usize,
        object_id: &str,
        function: &str,
        args: Vec<Value>,
    ) -> Exec<Value> {
        let mut p = CallFunctionOnParams::new(function);
        p.object_id = Some(object_id.to_owned().into());
        p.return_by_value = Some(true);
        p.await_promise = Some(true);
        if !args.is_empty() {
            p.arguments = Some(
                args.into_iter()
                    .map(|a| match a.get("$object").and_then(Value::as_str) {
                        Some(id) => CallArgument {
                            object_id: Some(id.to_owned().into()),
                            ..Default::default()
                        },
                        None => CallArgument {
                            value: Some(a),
                            ..Default::default()
                        },
                    })
                    .collect(),
            );
        }
        let r = self.page(ti).execute(p).await?;
        if let Some(ex) = &r.result.exception_details {
            return Err(BrowserError::Cdp(format!("script error: {}", ex.text)));
        }
        Ok(r.result.result.value.clone().unwrap_or(Value::Null))
    }

    async fn hit_test(&self, ti: usize, x: f64, y: f64) -> Exec<i64> {
        let mut p = GetNodeForLocationParams::new(x.round() as i64, y.round() as i64);
        p.include_user_agent_shadow_dom = Some(false);
        let r = self.page(ti).execute(p).await?;
        Ok(*r.result.backend_node_id.inner())
    }

    async fn box_of(&self, ti: usize, backend: i64) -> Exec<rp_perception::Rect> {
        let p = GetBoxModelParams {
            backend_node_id: Some(BackendNodeId::new(backend)),
            ..Default::default()
        };
        let r = self.page(ti).execute(p).await?;
        let q: Vec<f64> = r.result.model.border.inner().clone();
        if q.len() < 8 {
            return Err(BrowserError::Cdp("bad box model".into()));
        }
        let xs = [q[0], q[2], q[4], q[6]];
        let ys = [q[1], q[3], q[5], q[7]];
        let (x0, x1) = (
            xs.iter().copied().fold(f64::MAX, f64::min),
            xs.iter().copied().fold(f64::MIN, f64::max),
        );
        let (y0, y1) = (
            ys.iter().copied().fold(f64::MAX, f64::min),
            ys.iter().copied().fold(f64::MIN, f64::max),
        );
        Ok(rp_perception::Rect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    fn resolve_ref(&self, ti: usize, reference: &str) -> Exec<i64> {
        self.tabs[ti]
            .refs
            .resolve(reference)
            .ok_or_else(|| stale(reference))
    }

    /// Actionability: scroll into view, wait until the box is stable, hit-test the center.
    ///
    /// Returns the point to click and whether something else covers the element there.
    async fn actionable_point(
        &self,
        ti: usize,
        backend: i64,
        reference: &str,
    ) -> Exec<((f64, f64), bool)> {
        let p = ScrollIntoViewIfNeededParams {
            backend_node_id: Some(BackendNodeId::new(backend)),
            ..Default::default()
        };
        self.page(ti)
            .execute(p)
            .await
            .map_err(|_| stale(reference))?;
        let mut rect = self
            .box_of(ti, backend)
            .await
            .map_err(|_| stale(reference))?;
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let next = self
                .box_of(ti, backend)
                .await
                .map_err(|_| stale(reference))?;
            let moved = (next.x - rect.x).abs() > 1.0 || (next.y - rect.y).abs() > 1.0;
            rect = next;
            if !moved {
                break;
            }
        }
        if rect.is_empty() {
            return Err(action_err(format!(
                "Error: {reference} has no size on the page, so it cannot be clicked. It may be hidden."
            )));
        }
        self.mark(rect);
        let (vw, vh) = (f64::from(self.viewport.0), f64::from(self.viewport.1));
        let x = (rect.x + rect.width / 2.0).clamp(1.0, vw - 1.0);
        let y = (rect.y + rect.height / 2.0).clamp(1.0, vh - 1.0);
        let covered = match self.hit_test(ti, x, y).await {
            Ok(hit) if hit == backend => false,
            Ok(hit) => {
                let (target, hit_obj) = (
                    self.object_for(ti, backend).await?,
                    self.object_for(ti, hit).await?,
                );
                let reaches = self
                    .call_on(
                        ti,
                        &target,
                        js::CONTAINS,
                        vec![json!({ "$object": hit_obj })],
                    )
                    .await?;
                reaches != Value::Bool(true)
            }
            Err(_) => true,
        };
        Ok(((x, y), covered))
    }

    async fn point_of(&self, ti: usize, target: &Target) -> Exec<(f64, f64)> {
        match target {
            Target::Coordinate { x, y } => {
                let point = (*x as f64, *y as f64);
                self.mark_point(point);
                Ok(point)
            }
            Target::Ref { reference } => {
                let backend = self.resolve_ref(ti, reference)?;
                Ok(self.actionable_point(ti, backend, reference).await?.0)
            }
        }
    }

    async fn mouse(
        &self,
        ti: usize,
        kind: DispatchMouseEventType,
        (x, y): (f64, f64),
        button: MouseButton,
        clicks: i64,
        modifiers: i64,
    ) -> Exec<()> {
        let mut p = DispatchMouseEventParams::new(kind, x, y);
        p.click_count = Some(clicks);
        p.modifiers = Some(modifiers);
        p.buttons = Some(match &button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
            _ => 0,
        });
        p.button = Some(button);
        self.page(ti).execute(p).await?;
        Ok(())
    }

    async fn click_at(
        &self,
        ti: usize,
        point: (f64, f64),
        button: MouseButton,
        count: i64,
        modifiers: i64,
    ) -> Exec<()> {
        self.mouse(
            ti,
            DispatchMouseEventType::MouseMoved,
            point,
            MouseButton::None,
            0,
            modifiers,
        )
        .await?;
        for n in 1..=count {
            self.mouse(
                ti,
                DispatchMouseEventType::MousePressed,
                point,
                button.clone(),
                n,
                modifiers,
            )
            .await?;
            self.mouse(
                ti,
                DispatchMouseEventType::MouseReleased,
                point,
                button.clone(),
                n,
                modifiers,
            )
            .await?;
        }
        Ok(())
    }

    async fn key_event(
        &self,
        ti: usize,
        kind: DispatchKeyEventType,
        chord: &input::Chord,
        modifiers: i64,
    ) -> Exec<()> {
        let mut p = DispatchKeyEventParams::new(kind);
        p.modifiers = Some(modifiers);
        p.key = Some(chord.key.key.clone());
        p.code = Some(chord.key.code.clone());
        p.windows_virtual_key_code = Some(chord.key.key_code);
        p.native_virtual_key_code = Some(chord.key.key_code);
        if matches!(p.r#type, DispatchKeyEventType::KeyDown) {
            p.text = chord.key.text.clone();
            p.unmodified_text = chord.key.text.clone();
            if !chord.commands.is_empty() {
                p.commands = Some(chord.commands.clone());
            }
        }
        self.page(ti).execute(p).await?;
        Ok(())
    }

    async fn press(&self, ti: usize, chord: &input::Chord, hold: Option<Duration>) -> Exec<()> {
        let down = if chord.key.text.is_some() {
            DispatchKeyEventType::KeyDown
        } else {
            DispatchKeyEventType::RawKeyDown
        };
        let down = if chord.commands.is_empty() {
            down
        } else {
            DispatchKeyEventType::KeyDown
        };
        self.key_event(ti, down, chord, chord.modifiers).await?;
        if let Some(h) = hold {
            tokio::time::sleep(h).await;
        }
        self.key_event(ti, DispatchKeyEventType::KeyUp, chord, chord.modifiers)
            .await
    }

    async fn screenshot_block(
        &self,
        ti: usize,
        clip: Option<([f64; 4], f64)>,
    ) -> Exec<ContentBlock> {
        let mut p = CaptureScreenshotParams {
            format: Some(CaptureScreenshotFormat::Jpeg),
            quality: Some(75),
            ..Default::default()
        };
        let (mut w, mut h) = self.viewport;
        if let Some(([x, y, cw, ch], scale)) = clip {
            let scroll: Vec<f64> = self
                .page(ti)
                .evaluate_expression(EvaluateParams::new("[window.scrollX, window.scrollY]"))
                .await?
                .into_value()
                .unwrap_or_else(|_| vec![0.0, 0.0]);
            let (sx, sy) = (
                scroll.first().copied().unwrap_or(0.0),
                scroll.get(1).copied().unwrap_or(0.0),
            );
            p.clip = Some(ClipViewport {
                x: x + sx,
                y: y + sy,
                width: cw,
                height: ch,
                scale,
            });
            w = (cw * scale).round() as u32;
            h = (ch * scale).round() as u32;
        }
        let r = self.page(ti).execute(p).await?;
        let data: &str = r.result.data.as_ref();
        Ok(ContentBlock::Image {
            media_type: "image/jpeg".into(),
            data: data.to_owned(),
            width: w,
            height: h,
        })
    }

    /// A screenshot of the viewport, shrunk to the image limits if needed and with numbered
    /// boxes when `marks` is set, followed by its legend. Updates the coordinate scale.
    async fn screenshot_blocks(&mut self, ti: usize, marks: bool) -> Exec<Vec<ContentBlock>> {
        let p = CaptureScreenshotParams {
            format: Some(CaptureScreenshotFormat::Jpeg),
            quality: Some(i64::from(SCREENSHOT_QUALITY)),
            ..Default::default()
        };
        let r = self.page(ti).execute(p).await?;
        let raw: &str = r.result.data.as_ref();
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(raw)
            .map_err(|e| BrowserError::Cdp(format!("screenshot data: {e}")))?;
        let (mut boxes, mut legend) = (Vec::new(), Vec::new());
        if marks {
            let tree = self.capture_tree(ti).await?;
            (boxes, legend) = som::marks_for(&tree, &mut self.tabs[ti].refs);
            self.tabs[ti].tree = Some(tree);
        }
        let shot = som::render_screenshot(&jpeg, self.viewport, &boxes, SCREENSHOT_QUALITY)
            .map_err(|e| BrowserError::Cdp(e.to_string()))?;
        self.scale = shot.scale;
        let mut text = format!(
            "Screenshot of the viewport ({}x{}).",
            self.viewport.0, self.viewport.1
        );
        if !shot.scale.is_identity() {
            text.push_str(&format!(
                " The image is scaled to {}x{}; give coordinates in image pixels.",
                shot.width, shot.height
            ));
        }
        let mut blocks = vec![
            ContentBlock::Text { text },
            ContentBlock::Image {
                media_type: "image/jpeg".into(),
                data: base64::engine::general_purpose::STANDARD.encode(&shot.jpeg),
                width: shot.width,
                height: shot.height,
            },
        ];
        if !legend.is_empty() {
            blocks.push(ContentBlock::Text {
                text: format!(
                    "Numbered boxes on the screenshot: box N is element ref_N.\n{}",
                    legend.join("\n")
                ),
            });
        }
        Ok(blocks)
    }

    /// `find` through a model, with word matching as the fallback.
    async fn semantic_find(
        &mut self,
        ti: usize,
        tree: &PageTree,
        finder: &dyn SemanticFind,
        query: &str,
    ) -> String {
        let candidates =
            rp_perception::candidates(tree, &mut self.tabs[ti].refs, FIND_CANDIDATE_CHARS);
        if candidates.is_empty() || query.trim().is_empty() {
            return rp_perception::find(tree, &mut self.tabs[ti].refs, query);
        }
        match finder.pick(query, &candidates).await {
            Ok(picked) => rp_perception::format_picked(tree, &mut self.tabs[ti].refs, &picked)
                .unwrap_or_else(|| {
                    format!("No elements match \"{query}\". Try read_page with filter \"all\".")
                }),
            Err(e) => {
                tracing::info!("semantic find failed, using word matching: {e}");
                rp_perception::find(tree, &mut self.tabs[ti].refs, query)
            }
        }
    }

    async fn capture_tree(&mut self, ti: usize) -> Exec<PageTree> {
        let raw = capture::snapshot(self.page(ti)).await?;
        Ok(PageTree::build(&raw))
    }

    /// Adopts tabs the page opened (`target=_blank`, `window.open`); the newest becomes active.
    async fn adopt_popups(&mut self, before: &HashSet<String>) -> Option<(String, String)> {
        let infos = {
            let b = self.browser.lock().await;
            bounded(b.execute(GetTargetsParams::default()))
                .await
                .ok()?
                .result
                .target_infos
                .clone()
        };
        let mut opened = None;
        for info in infos {
            let ours = info.browser_context_id.as_ref() == Some(&self.context);
            if info.r#type != "page" || !ours || before.contains(info.target_id.inner()) {
                continue;
            }
            if self
                .tabs
                .iter()
                .any(|t| &t.target_id == info.target_id.inner())
            {
                continue;
            }
            let mut page = None;
            for _ in 0..20 {
                let found = {
                    let b = self.browser.lock().await;
                    bounded(b.get_page(TargetId::new(info.target_id.inner().clone()))).await
                };
                match found {
                    Ok(p) => {
                        page = Some(p);
                        break;
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
            let Some(page) = page else { continue };
            let url = info.url.clone();
            if let Ok(id) = self.adopt(page, &url).await {
                if let Some(i) = self.active {
                    wait::settle(&self.tabs[i], 0, &self.alive).await;
                }
                opened = Some((id, url));
            }
        }
        opened
    }

    /// Checks the final URL of every tab after redirects; blocked tabs go to `about:blank`.
    async fn enforce_url_policy(&self) -> Exec<()> {
        for t in &self.tabs {
            let url = t.page.url().await.ok().flatten().unwrap_or_default();
            if !(url.starts_with("http:") || url.starts_with("https:")) {
                continue;
            }
            if let Decision::Deny { reason } = self.opts.policy.check_url(&url) {
                let _ = t.page.goto("about:blank").await;
                return Err(action_err(format!(
                    "Error: the page went to {url}, which is blocked: {reason}. The tab was cleared."
                )));
            }
        }
        Ok(())
    }

    // ---- members -------------------------------------------------------------------------

    async fn perform(&mut self, ti: usize, action: &BrowserAction) -> Exec<Output> {
        match action {
            BrowserAction::Navigate { url } => self.navigate(ti, url).await,
            BrowserAction::Screenshot | BrowserAction::Zoom { .. }
                if self.opts.features.vision == VisionMode::Never =>
            {
                Err(action_err(
                    "Error: screenshots are turned off for this model. Use read_page, find or get_page_text.",
                ))
            }
            BrowserAction::Screenshot => {
                let blocks = self
                    .screenshot_blocks(ti, self.opts.features.set_of_mark)
                    .await?;
                Ok(Output {
                    blocks,
                    opened: None,
                })
            }
            BrowserAction::Zoom { region } => {
                let [x0, y0, x1, y1] = region.map(|v| v as f64);
                let (w, h) = (x1 - x0, y1 - y0);
                if w <= 0.0 || h <= 0.0 {
                    return Err(action_err(
                        "Error: zoom region must be [x0, y0, x1, y1] with x1 > x0 and y1 > y0.",
                    ));
                }
                let scale = (f64::from(self.viewport.0) / w)
                    .min(f64::from(self.viewport.1) / h)
                    .clamp(0.1, 4.0);
                let mut img = self
                    .screenshot_block(ti, Some(([x0, y0, w, h], scale)))
                    .await?;
                fit_image(&mut img)?;
                Ok(Output {
                    blocks: vec![img],
                    opened: None,
                })
            }
            BrowserAction::LeftClick { target, modifiers } => {
                self.click(
                    ti,
                    target,
                    MouseButton::Left,
                    1,
                    modifiers.as_deref(),
                    "Clicked",
                )
                .await
            }
            BrowserAction::RightClick { target, modifiers } => {
                self.click(
                    ti,
                    target,
                    MouseButton::Right,
                    1,
                    modifiers.as_deref(),
                    "Right-clicked",
                )
                .await
            }
            BrowserAction::MiddleClick { target, modifiers } => {
                self.click(
                    ti,
                    target,
                    MouseButton::Middle,
                    1,
                    modifiers.as_deref(),
                    "Middle-clicked",
                )
                .await
            }
            BrowserAction::DoubleClick { target, modifiers } => {
                self.click(
                    ti,
                    target,
                    MouseButton::Left,
                    2,
                    modifiers.as_deref(),
                    "Double-clicked",
                )
                .await
            }
            BrowserAction::TripleClick { target, modifiers } => {
                self.click(
                    ti,
                    target,
                    MouseButton::Left,
                    3,
                    modifiers.as_deref(),
                    "Triple-clicked",
                )
                .await
            }
            BrowserAction::Hover { target } | BrowserAction::MouseMove { target } => {
                let pt = self.point_of(ti, target).await?;
                self.mouse(
                    ti,
                    DispatchMouseEventType::MouseMoved,
                    pt,
                    MouseButton::None,
                    0,
                    0,
                )
                .await?;
                Ok(Output::text(format!(
                    "Moved the pointer to {}.",
                    describe_target(target)
                )))
            }
            BrowserAction::LeftClickDrag { from, target } => {
                let a = self.point_of(ti, from).await?;
                let b = self.point_of(ti, target).await?;
                self.mouse(
                    ti,
                    DispatchMouseEventType::MouseMoved,
                    a,
                    MouseButton::None,
                    0,
                    0,
                )
                .await?;
                self.mouse(
                    ti,
                    DispatchMouseEventType::MousePressed,
                    a,
                    MouseButton::Left,
                    1,
                    0,
                )
                .await?;
                for step in 1..=10 {
                    let t = f64::from(step) / 10.0;
                    let p = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                    self.mouse(
                        ti,
                        DispatchMouseEventType::MouseMoved,
                        p,
                        MouseButton::Left,
                        0,
                        0,
                    )
                    .await?;
                }
                self.mouse(
                    ti,
                    DispatchMouseEventType::MouseReleased,
                    b,
                    MouseButton::Left,
                    1,
                    0,
                )
                .await?;
                Ok(Output::text(format!(
                    "Dragged from {} to {}.",
                    describe_target(from),
                    describe_target(target)
                )))
            }
            BrowserAction::LeftMouseDown { target } => {
                let pt = self.point_of(ti, target).await?;
                self.mouse(
                    ti,
                    DispatchMouseEventType::MouseMoved,
                    pt,
                    MouseButton::None,
                    0,
                    0,
                )
                .await?;
                self.mouse(
                    ti,
                    DispatchMouseEventType::MousePressed,
                    pt,
                    MouseButton::Left,
                    1,
                    0,
                )
                .await?;
                Ok(Output::text(format!(
                    "Pressed the left button at {}.",
                    describe_target(target)
                )))
            }
            BrowserAction::LeftMouseUp { target } => {
                let pt = self.point_of(ti, target).await?;
                self.mouse(
                    ti,
                    DispatchMouseEventType::MouseMoved,
                    pt,
                    MouseButton::Left,
                    0,
                    0,
                )
                .await?;
                self.mouse(
                    ti,
                    DispatchMouseEventType::MouseReleased,
                    pt,
                    MouseButton::Left,
                    1,
                    0,
                )
                .await?;
                Ok(Output::text(format!(
                    "Released the left button at {}.",
                    describe_target(target)
                )))
            }
            BrowserAction::Scroll {
                target,
                scroll_direction,
                scroll_amount,
            } => {
                let pt = self.point_of(ti, target).await?;
                let notches = f64::from(scroll_amount.unwrap_or(3).clamp(1, 10));
                let (dx, dy) = match scroll_direction {
                    ScrollDirection::Up => (0.0, -100.0 * notches),
                    ScrollDirection::Down => (0.0, 100.0 * notches),
                    ScrollDirection::Left => (-100.0 * notches, 0.0),
                    ScrollDirection::Right => (100.0 * notches, 0.0),
                };
                let mut p =
                    DispatchMouseEventParams::new(DispatchMouseEventType::MouseWheel, pt.0, pt.1);
                p.delta_x = Some(dx);
                p.delta_y = Some(dy);
                self.page(ti).execute(p).await?;
                tokio::time::sleep(Duration::from_millis(300)).await;
                Ok(Output::text(
                    format!(
                        "Scrolled {scroll_direction:?} by {notches} at ({}, {}).",
                        pt.0, pt.1
                    )
                    .to_lowercase(),
                ))
            }
            BrowserAction::ScrollTo { target } => {
                let Target::Ref { reference } = target else {
                    return Err(action_err("Error: scroll_to needs a ref target."));
                };
                let backend = self.resolve_ref(ti, reference)?;
                let p = ScrollIntoViewIfNeededParams {
                    backend_node_id: Some(BackendNodeId::new(backend)),
                    ..Default::default()
                };
                self.page(ti)
                    .execute(p)
                    .await
                    .map_err(|_| stale(reference))?;
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(Output::text(format!("Scrolled {reference} into view.")))
            }
            BrowserAction::Type { text } => {
                self.page(ti)
                    .execute(InsertTextParams::new(text.clone()))
                    .await?;
                Ok(Output::text(format!(
                    "Typed {} characters.",
                    text.chars().count()
                )))
            }
            BrowserAction::Key { text, repeat } => {
                let seq =
                    input::parse_sequence(text).map_err(|e| action_err(format!("Error: {e}")))?;
                for _ in 0..repeat.unwrap_or(1).clamp(1, 100) {
                    for chord in &seq {
                        self.press(ti, chord, None).await?;
                    }
                }
                Ok(Output::text(format!("Pressed {text}.")))
            }
            BrowserAction::HoldKey { text, duration } => {
                let chord =
                    input::parse_chord(text).map_err(|e| action_err(format!("Error: {e}")))?;
                self.press(
                    ti,
                    &chord,
                    Some(Duration::from_secs_f64(duration.clamp(0.0, 30.0))),
                )
                .await?;
                Ok(Output::text(format!("Held {text} for {duration} seconds.")))
            }
            BrowserAction::ReadPage {
                filter,
                depth,
                reference,
            } => {
                let tree = self.capture_tree(ti).await?;
                let opts = ReadOptions {
                    filter: *filter,
                    depth: *depth,
                    reference: reference.clone(),
                    max_chars: None,
                };
                let text = rp_perception::read_page(&tree, &mut self.tabs[ti].refs, &opts)
                    .map_err(|e| action_err(e.to_string()))?;
                self.tabs[ti].tree = Some(tree);
                Ok(Output::text(text))
            }
            BrowserAction::Find { query } => {
                let tree = self.capture_tree(ti).await?;
                let text = match self.opts.features.finder.clone() {
                    Some(finder) => self.semantic_find(ti, &tree, finder.as_ref(), query).await,
                    None => rp_perception::find(&tree, &mut self.tabs[ti].refs, query),
                };
                self.tabs[ti].tree = Some(tree);
                Ok(Output::text(text))
            }
            BrowserAction::GetPageText => {
                let page = self.page(ti);
                let title = page.get_title().await.ok().flatten().unwrap_or_default();
                let body: String = page
                    .evaluate_expression(EvaluateParams::new(js::PAGE_TEXT))
                    .await?
                    .into_value()
                    .unwrap_or_default();
                let mut text: String = body
                    .lines()
                    .map(str::trim_end)
                    .filter(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.chars().count() > GET_PAGE_TEXT_CHARS {
                    text = text.chars().take(GET_PAGE_TEXT_CHARS).collect();
                    text.push_str("\n[Text truncated at 50000 characters.]");
                }
                Ok(Output::text(format!("Title: {title}\n\n{text}")))
            }
            BrowserAction::FormInput { target, value } => {
                let Target::Ref { reference } = target else {
                    return Err(action_err("Error: form_input needs a ref target."));
                };
                let backend = self.resolve_ref(ti, reference)?;
                if let Ok(rect) = self.box_of(ti, backend).await {
                    self.mark(rect);
                }
                let object = self
                    .object_for(ti, backend)
                    .await
                    .map_err(|_| stale(reference))?;
                let r = self
                    .call_on(ti, &object, js::FORM_INPUT, vec![value.clone()])
                    .await?;
                let msg = r.as_str().unwrap_or("done").to_owned();
                if let Some(err) = msg.strip_prefix("ERR:") {
                    return Err(action_err(format!("Error: {err}")));
                }
                Ok(Output::text(format!("Set {reference}: {msg}.")))
            }
            BrowserAction::NewTab
            | BrowserAction::ListTabs
            | BrowserAction::SwitchTab { .. }
            | BrowserAction::CloseTab { .. }
            | BrowserAction::Wait { .. } => Ok(Output::default()),
        }
    }

    async fn click(
        &mut self,
        ti: usize,
        target: &Target,
        button: MouseButton,
        count: i64,
        modifiers: Option<&str>,
        verb: &str,
    ) -> Exec<Output> {
        let mods =
            input::parse_modifiers(modifiers).map_err(|e| action_err(format!("Error: {e}")))?;
        match target {
            Target::Coordinate { x, y } => {
                self.mark_point((*x as f64, *y as f64));
                self.click_at(ti, (*x as f64, *y as f64), button, count, mods)
                    .await?;
                Ok(Output::text(format!("{verb} at ({x}, {y}).")))
            }
            Target::Ref { reference } => {
                let backend = self.resolve_ref(ti, reference)?;
                let (point, covered) = self.actionable_point(ti, backend, reference).await?;
                if covered && button == MouseButton::Left && count == 1 && mods == 0 {
                    // Fallback: another element covers it at its center; click through a script.
                    tracing::info!(
                        reference,
                        "element covered at its center, using element.click()"
                    );
                    let object = self
                        .object_for(ti, backend)
                        .await
                        .map_err(|_| stale(reference))?;
                    self.call_on(ti, &object, js::JS_CLICK, Vec::new()).await?;
                    return Ok(Output::text(format!(
                        "{verb} element {reference}. Another element covered it, so RustPilot clicked it with a script; check the result."
                    )));
                }
                self.click_at(ti, point, button, count, mods).await?;
                Ok(Output::text(format!("{verb} element {reference}.")))
            }
        }
    }

    async fn navigate(&mut self, ti: usize, raw: &str) -> Exec<Output> {
        let page = self.page(ti).clone();
        match raw.trim() {
            "back" | "forward" => {
                let script = if raw.trim() == "back" {
                    "history.back()"
                } else {
                    "history.forward()"
                };
                page.evaluate_expression(EvaluateParams::new(script))
                    .await?;
            }
            "reload" => {
                page.execute(ReloadParams::default()).await?;
            }
            url => {
                let target = normalize_url(url)?;
                match tokio::time::timeout(NAVIGATION_TIMEOUT, page.goto(target.as_str())).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        // net::ERR_* failures are real; other errors often mean the load is still running.
                        if msg.contains("net::ERR") {
                            return Err(action_err(format!(
                                "Error: could not load {target}: {msg}"
                            )));
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        let final_url = page.url().await.ok().flatten().unwrap_or_default();
        Ok(Output::text(format!("Navigated to {final_url}.")))
    }
}

/// What a member returns before the state block is added.
#[derive(Default)]
struct Output {
    blocks: Vec<ContentBlock>,
    /// A tab this call opened: (tab id, URL it was opened at).
    opened: Option<(String, String)>,
}

impl Output {
    fn text(t: impl Into<String>) -> Self {
        Self {
            blocks: vec![ContentBlock::Text { text: t.into() }],
            opened: None,
        }
    }
}

/// Shrinks an image block that is larger than the model's image limits.
fn fit_image(block: &mut ContentBlock) -> Exec<()> {
    let ContentBlock::Image {
        data,
        width,
        height,
        ..
    } = block
    else {
        return Ok(());
    };
    if rp_perception::vision::fit(*width, *height) == (*width, *height) {
        return Ok(());
    }
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|e| BrowserError::Cdp(format!("screenshot data: {e}")))?;
    if let Some((small, w, h)) = rp_perception::vision::fit_jpeg(&jpeg, SCREENSHOT_QUALITY)
        .map_err(|e| BrowserError::Cdp(e.to_string()))?
    {
        *data = base64::engine::general_purpose::STANDARD.encode(small);
        (*width, *height) = (w, h);
    }
    Ok(())
}

fn describe_target(t: &Target) -> String {
    match t {
        Target::Ref { reference } => format!("element {reference}"),
        Target::Coordinate { x, y } => format!("({x}, {y})"),
    }
}

fn parse_info(json_text: &str) -> Option<ElementInfo> {
    let v: Value = serde_json::from_str(json_text).ok()?;
    let s = |k: &str| v[k].as_str().map(str::to_owned);
    Some(ElementInfo {
        role: s("role").unwrap_or_default(),
        name: s("name").unwrap_or_default(),
        tag: s("tag").unwrap_or_default(),
        input_type: s("input_type").map(|t| t.to_ascii_lowercase()),
        autocomplete: s("autocomplete").map(|a| a.to_ascii_lowercase()),
    })
}

/// `navigate` rules of the toolset: no scheme means `https://`; only http and https.
fn normalize_url(raw: &str) -> Exec<String> {
    let raw = raw.trim();
    let parsed = match url::Url::parse(raw) {
        // "localhost:8080" and "example.com:443/x" parse with the host as the scheme.
        Ok(u)
            if !raw.contains("://")
                && u.scheme() != "http"
                && u.scheme() != "https"
                && (u.scheme() == "localhost" || u.scheme().contains('.')) =>
        {
            url::Url::parse(&format!("https://{raw}"))
        }
        Ok(u) => Ok(u),
        Err(url::ParseError::RelativeUrlWithoutBase) => url::Url::parse(&format!("https://{raw}")),
        Err(e) => return Err(action_err(format!("Error: invalid URL {raw:?}: {e}"))),
    }
    .map_err(|e| action_err(format!("Error: invalid URL {raw:?}: {e}")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(action_err(format!(
            "Error: only http and https URLs can be opened, not {}:",
            parsed.scheme()
        )));
    }
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_urls_like_the_toolset() {
        assert_eq!(
            normalize_url("example.com").unwrap(),
            "https://example.com/"
        );
        assert_eq!(
            normalize_url("localhost:8080/a").unwrap(),
            "https://localhost:8080/a"
        );
        assert_eq!(normalize_url("http://x.vn/a").unwrap(), "http://x.vn/a");
        assert!(normalize_url("javascript:alert(1)").is_err());
        assert!(normalize_url("file:///etc/passwd").is_err());
        assert!(normalize_url("data:text/html,hi").is_err());
        assert!(normalize_url("chrome://settings").is_err());
    }

    #[test]
    fn cleans_state_text() {
        assert_eq!(clean("a\nb\u{2028}c"), "a b c");
        assert_eq!(clean(&"x".repeat(5000)).len(), 4096);
    }
}
