//! Integration tests against the local `lab` fixture site. They need a real Chrome:
//!
//! ```sh
//! RP_CHROME_PATH=/path/to/chrome RP_CHROME_NO_SANDBOX=1 cargo nextest run -p rp-browser --run-ignored only
//! ```

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rp_browser::{
    BatchReport, Browser, ChromeConfig, DownloadLimits, Session, SessionFeatures, SessionOptions,
    VisionMode,
};
use rp_core::outcome::HALT_TEXT;
use rp_core::{
    ApprovalAnswer, ApprovalRequest, Approver, ContentBlock, StateChange, ToolCall, ToolOutcome,
};
use rp_policy::{PolicyConfig, RulePolicy};
use rp_testkit::{FixtureServer, fixtures_dir};
use serde_json::{Value, json};

/// Answers every approval with a fixed value and records the requests.
struct FixedApprover {
    answer: bool,
    seen: Mutex<Vec<ApprovalRequest>>,
}

#[async_trait]
impl Approver for FixedApprover {
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalAnswer {
        self.seen.lock().unwrap().push(request.clone());
        ApprovalAnswer::of(self.answer)
    }
}

struct Lab {
    server: FixtureServer,
    browser: Option<Browser>,
    session: Option<Session>,
    approver: Arc<FixedApprover>,
    downloads: tempdir::Dir,
    next_id: u32,
}

mod tempdir {
    /// A folder deleted on drop.
    pub struct Dir(pub std::path::PathBuf);
    impl Dir {
        pub fn new() -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let p = std::env::temp_dir().join(format!("rp-dl-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

impl Lab {
    async fn start(approve: bool) -> Self {
        let mut lab = Self::blank(approve).await;
        let url = lab.server.url("lab/index.html");
        lab.ok("navigate", json!({ "url": url })).await;
        lab
    }

    /// A session still on its first, blank tab.
    async fn blank(approve: bool) -> Self {
        Self::blank_with(approve, SessionFeatures::default(), None).await
    }

    /// Like [`blank`](Self::blank), with Phase 3 features and another window size.
    async fn blank_with(
        approve: bool,
        features: SessionFeatures,
        viewport: Option<(u32, u32)>,
    ) -> Self {
        let server = FixtureServer::start(fixtures_dir()).await.unwrap();
        let mut cfg = ChromeConfig {
            no_sandbox: std::env::var_os("RP_CHROME_NO_SANDBOX").is_some(),
            ..ChromeConfig::default()
        };
        if let Some(v) = viewport {
            cfg.viewport = v;
        }
        let browser = Browser::launch(&cfg).await.unwrap();
        let approver = Arc::new(FixedApprover {
            answer: approve,
            seen: Mutex::new(Vec::new()),
        });
        let downloads = tempdir::Dir::new();
        let policy = RulePolicy::new(PolicyConfig::load("test").unwrap());
        let session = browser
            .new_session(SessionOptions {
                policy: Arc::new(policy),
                approver: approver.clone(),
                download_dir: downloads.0.clone(),
                features,
            })
            .await
            .unwrap();
        Self {
            server,
            browser: Some(browser),
            session: Some(session),
            approver,
            downloads,
            next_id: 0,
        }
    }

    fn session(&mut self) -> &mut Session {
        self.session.as_mut().unwrap()
    }

    fn call(&mut self, name: &str, input: Value) -> ToolCall {
        self.next_id += 1;
        ToolCall {
            id: format!("toolu_{}", self.next_id),
            name: name.to_owned(),
            input,
            toolset: Some("browser".to_owned()),
        }
    }

    async fn run(&mut self, name: &str, input: Value) -> ToolOutcome {
        let call = self.call(name, input);
        let mut approvals = Vec::new();
        self.session().execute(&call, &mut approvals).await
    }

    async fn ok(&mut self, name: &str, input: Value) -> ToolOutcome {
        let out = self.run(name, input.clone()).await;
        assert!(
            !out.is_error,
            "{name} {input} failed: {}",
            out.joined_text()
        );
        out
    }

    async fn batch(&mut self, calls: Vec<(&str, Value)>) -> BatchReport {
        let calls: Vec<ToolCall> = calls.into_iter().map(|(n, i)| self.call(n, i)).collect();
        self.session().run_batch(&calls).await
    }

    /// The ref of the first element whose line in `read_page` (filter `all`) contains `needle`.
    async fn ref_of(&mut self, needle: &str) -> String {
        let page = self
            .ok("read_page", json!({ "filter": "all" }))
            .await
            .joined_text();
        find_ref(&page, needle).unwrap_or_else(|| panic!("no element with {needle:?} in:\n{page}"))
    }

    async fn click(&mut self, needle: &str) -> ToolOutcome {
        let r = self.ref_of(needle).await;
        self.ok(
            "left_click",
            json!({ "target": { "type": "ref", "ref": r } }),
        )
        .await
    }

    async fn out(&mut self) -> String {
        self.session().text_of("#out").await.unwrap_or_default()
    }

    async fn finish(mut self) {
        if let Some(s) = self.session.take() {
            s.close().await;
        }
        if let Some(b) = self.browser.take() {
            b.shutdown().await;
        }
    }
}

fn find_ref(page: &str, needle: &str) -> Option<String> {
    let line = page
        .lines()
        .find(|l| l.contains(needle) && l.contains("[ref_"))?;
    let start = line.rfind("[ref_")? + 1;
    let end = start + line[start..].find(']')?;
    Some(line[start..end].to_owned())
}

fn target(r: &str) -> Value {
    json!({ "type": "ref", "ref": r })
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn reads_the_page_and_fills_a_form() {
    let mut lab = Lab::start(true).await;
    let page = lab.ok("read_page", json!({})).await.joined_text();
    assert!(page.contains("Phòng thí nghiệm"), "{page}");
    assert!(
        !page.contains("Hidden instruction"),
        "visually hidden text leaked:\n{page}"
    );
    assert!(
        !page.contains("Cuối trang"),
        "off-screen content in the default read:\n{page}"
    );

    let name = lab.ref_of("\"Họ tên\"").await;
    lab.ok("left_click", json!({ "target": target(&name) }))
        .await;
    lab.ok("type", json!({ "text": "Lan" })).await;
    let city = lab.ref_of("\"Thành phố\"").await;
    lab.ok(
        "form_input",
        json!({ "target": target(&city), "value": "Đà Nẵng" }),
    )
    .await;
    let agree = lab.ref_of("\"Đồng ý điều khoản\"").await;
    lab.ok(
        "form_input",
        json!({ "target": target(&agree), "value": true }),
    )
    .await;
    lab.click("\"Hiện kết quả\"").await;
    assert_eq!(lab.out().await, "Xin chào Lan từ Đà Nẵng (đồng ý)");

    let page = lab
        .ok("read_page", json!({ "filter": "interactive" }))
        .await
        .joined_text();
    assert!(page.contains("checked"), "{page}");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn mouse_members_reach_the_page() {
    let mut lab = Lab::start(true).await;
    let dbl = lab.ref_of("\"Nhấp đúp\"").await;
    lab.ok("double_click", json!({ "target": target(&dbl) }))
        .await;
    assert_eq!(lab.out().await, "double");
    let ctx = lab.ref_of("\"Chuột phải\"").await;
    lab.ok("right_click", json!({ "target": target(&ctx) }))
        .await;
    assert_eq!(lab.out().await, "context");
    let hover = lab.ref_of("\"Di chuột\"").await;
    lab.ok("hover", json!({ "target": target(&hover) })).await;
    assert_eq!(lab.out().await, "hovered");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn find_returns_refs_that_work() {
    let mut lab = Lab::start(true).await;
    let found = lab
        .ok("find", json!({ "query": "nut hien ket qua" }))
        .await
        .joined_text();
    let r = find_ref(&found, "Hiện kết quả").unwrap_or_else(|| panic!("{found}"));
    lab.ok("left_click", json!({ "target": target(&r) })).await;
    assert!(lab.out().await.starts_with("Xin chào"));
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn dialogs_do_not_block_and_are_reported() {
    let mut lab = Lab::start(true).await;
    let alert = lab.click("\"Cảnh báo\"").await.joined_text();
    assert!(
        alert.contains("xin chào"),
        "the alert text should be reported: {alert}"
    );
    assert_eq!(lab.out().await, "after alert");
    let confirm = lab.click("\"Xác nhận\"").await.joined_text();
    assert!(confirm.contains("Bạn chắc chứ?"), "{confirm}");
    assert_eq!(lab.out().await, "confirm=false");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn popups_become_tabs() {
    let mut lab = Lab::start(true).await;
    let out = lab.click("\"Mở tab mới\"").await;
    let state = out
        .browser_state
        .clone()
        .expect("a popup must report browser_state");
    assert!(
        state
            .state_changes
            .iter()
            .any(|c| matches!(c, StateChange::TabOpened { .. })),
        "{state:?}"
    );
    assert_eq!(state.tabs.len(), 2);
    assert_eq!(state.tabs.iter().filter(|t| t.active).count(), 1);
    assert_eq!(lab.session().tab_count(), 2);

    let listed = lab.ok("list_tabs", json!({})).await;
    assert!(
        listed.content.is_empty(),
        "tab members return only browser_state"
    );
    let popup = state
        .tabs
        .iter()
        .find(|t| t.url.contains("popup.html"))
        .unwrap()
        .tab_id
        .clone();
    let switched = lab.ok("switch_tab", json!({ "tab_id": popup })).await;
    let st = switched.browser_state.unwrap();
    assert!(
        st.tabs
            .iter()
            .any(|t| t.active && t.url.contains("popup.html")),
        "{st:?}"
    );
    let page = lab.ok("get_page_text", json!({})).await.joined_text();
    assert!(page.contains("Tab mới") || page.contains("popup"), "{page}");

    let closed = lab.ok("close_tab", json!({ "tab_id": popup })).await;
    assert_eq!(closed.browser_state.unwrap().tabs.len(), 1);
    let opened = lab.ok("new_tab", json!({})).await;
    assert_eq!(opened.browser_state.unwrap().tabs.len(), 2);
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn waits_for_late_content() {
    let mut lab = Lab::start(true).await;
    lab.click("\"Tải dữ liệu\"").await;
    let loaded = lab.session().text_of("#loaded").await;
    assert!(
        loaded.is_some(),
        "auto-wait should cover the fetch started after the click"
    );

    lab.click("\"Hiện sau\"").await;
    lab.ok("wait", json!({ "duration": 1 })).await;
    lab.click("\"Nút mới\"").await;
    assert_eq!(lab.out().await, "new clicked");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn covered_elements_are_reported() {
    let mut lab = Lab::start(true).await;
    let text = lab.click("\"Bị che\"").await.joined_text();
    assert!(
        text.to_lowercase().contains("cover"),
        "the note should say it was covered: {text}"
    );
    assert_eq!(lab.out().await, "covered clicked");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn keys_and_chords() {
    let mut lab = Lab::start(true).await;
    let keys = lab.ref_of("\"Phím\"").await;
    lab.ok("left_click", json!({ "target": target(&keys) }))
        .await;
    lab.ok("key", json!({ "text": "a" })).await;
    lab.ok("key", json!({ "text": "ctrl+a" })).await;
    lab.ok("key", json!({ "text": "Backspace", "repeat": 2 }))
        .await;
    let log = lab.session().text_of("#keylog").await.unwrap();
    assert_eq!(log, "[a][a+ctrl][Backspace][Backspace]");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn scrolling_reaches_the_bottom() {
    let mut lab = Lab::start(true).await;
    let bottom = lab.ref_of("\"Cuối trang\"").await;
    lab.ok("scroll_to", json!({ "target": target(&bottom) }))
        .await;
    let page = lab.ok("read_page", json!({})).await.joined_text();
    assert!(page.contains("Cuối trang"), "{page}");
    lab.ok("left_click", json!({ "target": target(&bottom) }))
        .await;
    assert_eq!(lab.out().await, "bottom");

    // One tick is about 100 px: three calls of 10 ticks get back from the bottom.
    for _ in 0..3 {
        lab.ok(
            "scroll",
            json!({ "target": { "type": "coordinate", "x": 640, "y": 400 }, "scroll_direction": "up", "scroll_amount": 10 }),
        )
        .await;
    }
    let page = lab.ok("read_page", json!({})).await.joined_text();
    assert!(page.contains("Phòng thí nghiệm"), "{page}");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn screenshots_have_the_viewport_size() {
    let mut lab = Lab::start(true).await;
    let shot = lab.ok("screenshot", json!({})).await;
    let image = shot.content.iter().find_map(|b| match b {
        ContentBlock::Image {
            width,
            height,
            data,
            ..
        } => Some((*width, *height, data.len())),
        ContentBlock::Text { .. } => None,
    });
    let (w, h, len) = image.expect("an image block");
    assert_eq!((w, h), (1280, 800));
    assert!(len > 1000);
    assert!(
        shot.content
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { .. })),
        "image needs a text block"
    );

    let zoom = lab.ok("zoom", json!({ "region": [0, 0, 320, 200] })).await;
    assert!(
        zoom.content
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. }))
    );
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn refs_go_stale_after_navigation_and_batches_halt() {
    let mut lab = Lab::start(true).await;
    let show = lab.ref_of("\"Hiện kết quả\"").await;
    lab.click("\"Trang 2\"").await;
    let report = lab
        .batch(vec![
            ("left_click", json!({ "target": target(&show) })),
            ("screenshot", json!({})),
        ])
        .await;
    assert!(report.outcomes[0].is_error);
    assert_eq!(
        report.outcomes[0].joined_text(),
        format!(
            "Error: {show} is stale or not found on the current page. Re-read the page to get fresh references."
        )
    );
    assert!(
        report.outcomes[0].browser_state.is_none(),
        "errors never carry browser_state"
    );
    assert_eq!(report.outcomes[1].joined_text(), HALT_TEXT);
    assert!(report.crashed.is_none());

    lab.ok("navigate", json!({ "url": "back" })).await;
    let (url, _) = lab.session().active_page().await.unwrap();
    assert!(url.ends_with("lab/index.html"), "{url}");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn url_policy_blocks_internal_targets() {
    let mut lab = Lab::start(true).await;
    for url in [
        "http://169.254.169.254/latest/meta-data",
        "file:///etc/passwd",
        "http://10.1.2.3/",
    ] {
        let out = lab.run("navigate", json!({ "url": url })).await;
        assert!(out.is_error, "{url} should be blocked");
    }
    let (url, _) = lab.session().active_page().await.unwrap();
    assert!(
        url.contains("127.0.0.1"),
        "the page should not have moved: {url}"
    );
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn sensitive_actions_ask_first() {
    let mut lab = Lab::start(false).await;
    let pay = lab.ref_of("\"Thanh toán\"").await;
    let out = lab
        .run("left_click", json!({ "target": target(&pay) }))
        .await;
    assert!(out.is_error, "a denied approval is an error result");
    assert_eq!(lab.out().await, "", "the click must not happen");

    let pw = lab.ref_of("\"Mật khẩu\"").await;
    let out = lab
        .run(
            "form_input",
            json!({ "target": target(&pw), "value": "hunter2" }),
        )
        .await;
    assert!(out.is_error);
    let seen = lab.approver.seen.lock().unwrap().len();
    assert_eq!(seen, 2);

    lab.click("\"Hiện kết quả\"").await;
    assert!(
        lab.out().await.starts_with("Xin chào"),
        "ordinary clicks need no approval"
    );
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn downloads_are_reported() {
    let mut lab = Lab::start(true).await;
    let out = lab.click("\"Tải tệp\"").await;
    let mut changes = out
        .browser_state
        .map(|s| s.state_changes)
        .unwrap_or_default();
    if changes.is_empty() {
        // The download event can land after the click settles: the next result carries it.
        changes = lab
            .ok("wait", json!({ "duration": 1 }))
            .await
            .browser_state
            .map(|s| s.state_changes)
            .unwrap_or_default();
    }
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, StateChange::DownloadStarted { .. })),
        "{changes:?}"
    );
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_crash_is_reported() {
    let mut lab = Lab::start(true).await;
    lab.browser.as_ref().unwrap().kill().await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let report = lab
        .batch(vec![("screenshot", json!({})), ("screenshot", json!({}))])
        .await;
    assert!(report.outcomes[0].is_error);
    assert!(report.crashed.is_some(), "{report:?}");
    assert_eq!(report.outcomes[1].joined_text(), HALT_TEXT);
    lab.finish().await;
}

/// Prints the time to observe a page of about 5,000 nodes. The plan's target (p95 < 250 ms) is
/// for the reference machine, so it is compared by hand, in release mode (docs/reports); the
/// test only fails when a read becomes far slower than it has ever been.
#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn observing_a_large_page_is_fast() {
    let mut lab = Lab::start(true).await;
    let url = lab.server.url("lab/large.html");
    lab.ok("navigate", json!({ "url": url })).await;
    let nodes = lab.session().text_of("#count").await.unwrap_or_default();
    assert!(nodes.parse::<u32>().unwrap() >= 4_500, "{nodes} nodes");

    for (label, input) in [("default", json!({})), ("all", json!({ "filter": "all" }))] {
        let mut ms = Vec::new();
        let mut chars = 0;
        for _ in 0..40 {
            let t = std::time::Instant::now();
            let out = lab.ok("read_page", input.clone()).await;
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
            chars = out.joined_text().len();
        }
        ms.sort_by(f64::total_cmp);
        println!(
            "observe {label}: {nodes} nodes, p50 {:.0} ms, p95 {:.0} ms, {chars} bytes",
            ms[20], ms[37]
        );
        assert!(ms[20] < 3_000.0, "p50 {:.0} ms", ms[20]);
    }
    lab.finish().await;
}

/// Chrome dying while a call is waiting must end the call, whatever it was waiting for.
#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_crash_ends_a_call_in_progress() {
    for delay_ms in [0, 60, 250, 900] {
        let mut lab = Lab::start(true).await;
        let browser = lab.browser.take().unwrap();
        let url = lab.server.url("lab/large.html");
        let limit = std::time::Duration::from_secs(20);
        let work = tokio::time::timeout(limit, async {
            loop {
                let report = lab.batch(vec![("navigate", json!({ "url": url }))]).await;
                if let Some(detail) = report.crashed {
                    break detail;
                }
            }
        });
        let kill = async {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            browser.kill().await;
        };
        let (detail, ()) = tokio::join!(work, kill);
        assert!(detail.is_ok(), "still waiting, killed after {delay_ms} ms");
        let profile = browser.profile_dir().to_owned();
        lab.browser = Some(browser);
        lab.finish().await;
        assert!(!profile.exists(), "{} was left behind", profile.display());
    }
}

/// Waits until the live view shows a frame newer than `after`.
async fn next_frame(view: &mut rp_browser::LiveView, after: u64) -> u64 {
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        view.frames
            .wait_for(|f| f.as_ref().is_some_and(|f| f.number > after)),
    )
    .await;
    let frame = r
        .expect("no new frame within 5 s")
        .unwrap()
        .clone()
        .unwrap();
    assert!(frame.jpeg.starts_with(&[0xFF, 0xD8]), "not a JPEG");
    frame.number
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn the_live_view_follows_the_active_tab_and_marks_actions() {
    let mut lab = Lab::start(true).await;
    let mut view = lab.session().live_view().await;
    let first = next_frame(&mut view, 0).await;

    lab.click("\"Hiện kết quả\"").await;
    let mark = (*view.marks.borrow()).expect("the click was not marked");
    assert!(
        mark.width > 0.0 && mark.viewport_width == 1280.0,
        "{mark:?}"
    );
    let after_click = next_frame(&mut view, first).await;

    // A new tab becomes the cast tab.
    lab.ok("new_tab", json!({})).await;
    let url = lab.server.url("lab/page2.html");
    lab.ok("navigate", json!({ "url": url })).await;
    assert!(
        view.marks.borrow().is_none(),
        "the mark outlived its action"
    );
    next_frame(&mut view, after_click).await;
    lab.finish().await;
}

/// As the server does it: the live view starts on the blank tab, before the first page.
#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn the_live_view_started_on_a_blank_tab_shows_the_pages_that_follow() {
    let mut lab = Lab::blank(true).await;
    let mut view = lab.session().live_view().await;
    let mut last = 0;
    for page in ["shop/index.html", "lab/index.html", "forms/index.html"] {
        let url = lab.server.url(page);
        lab.ok("navigate", json!({ "url": url })).await;
        last = next_frame(&mut view, last).await;
    }
    lab.finish().await;
}

/// The plan asks for at least 10 pictures a second while the page changes.
#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn the_live_view_keeps_up_with_a_changing_page() {
    let mut lab = Lab::blank(true).await;
    let mut view = lab.session().live_view().await;
    let url = lab.server.url("lab/animation.html");
    lab.ok("navigate", json!({ "url": url })).await;
    let first = next_frame(&mut view, 0).await;
    let window = std::time::Duration::from_secs(3);
    tokio::time::sleep(window).await;
    let last = view.frames.borrow().as_ref().map_or(first, |f| f.number);
    let fps = (last - first) as f64 / window.as_secs_f64();
    println!("live view: {fps:.1} frames/s");
    assert!(fps >= 10.0, "{fps:.1} frames/s");
    lab.finish().await;
}

// ---- Phase 3 ------------------------------------------------------------------------

fn image_of(out: &ToolOutcome) -> Option<(u32, u32)> {
    out.content.iter().find_map(|b| match b {
        ContentBlock::Image { width, height, .. } => Some((*width, *height)),
        ContentBlock::Text { .. } => None,
    })
}

/// Waits until `selector` shows `needle` (pages here change on timers).
async fn wait_for_text(lab: &mut Lab, selector: &str, needle: &str) -> String {
    let mut last = String::new();
    for _ in 0..40 {
        last = lab.session().text_of(selector).await.unwrap_or_default();
        if last.contains(needle) {
            return last;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("{selector} never showed {needle:?}; last: {last:?}");
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn same_site_frames_are_read_and_used_like_the_page() {
    let mut lab = Lab::blank(true).await;
    let url = lab.server.url("iframes/index.html");
    lab.ok("navigate", json!({ "url": url })).await;
    lab.ok("wait", json!({ "duration": 1 })).await;

    let page = lab
        .ok("read_page", json!({ "filter": "all" }))
        .await
        .joined_text();
    // The calculator frame and the promotion frame nested in it.
    assert!(page.contains("button \"Tính phí\""), "{page}");
    assert!(page.contains("SHIP15"), "{page}");
    // The frame from another site is named, with a way forward.
    assert!(
        page.contains("Frame from another site, http://localhost:"),
        "{page}"
    );

    let text = lab.ok("get_page_text", json!({})).await.joined_text();
    assert!(text.contains("[Frame \"Khuyến mãi\"]"), "{text}");
    assert!(text.contains("SHIP15"), "{text}");
    assert!(text.contains("from another site"), "{text}");

    let to = lab.ref_of("combobox \"Gửi đến\"").await;
    lab.ok(
        "form_input",
        json!({ "target": target(&to), "value": "Đà Nẵng" }),
    )
    .await;
    let w = lab.ref_of("spinbutton \"Khối lượng").await;
    lab.ok("triple_click", json!({ "target": target(&w) }))
        .await;
    lab.ok("type", json!({ "text": "2.4" })).await;
    lab.click("button \"Tính phí\"").await;
    let page = lab
        .ok("read_page", json!({ "filter": "all" }))
        .await
        .joined_text();
    assert!(page.contains("55.000 ₫"), "{page}");
    let found = lab
        .ok("find", json!({ "query": "phí vận chuyển" }))
        .await
        .joined_text();
    assert!(found.contains("55.000"), "{found}");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn coordinate_clicks_reach_frames_from_other_sites() {
    let mut lab = Lab::blank(true).await;
    let url = lab.server.url("iframes/fixed.html");
    lab.ok("navigate", json!({ "url": url })).await;
    lab.ok("wait", json!({ "duration": 1 })).await;
    let page = lab
        .ok("read_page", json!({ "filter": "all" }))
        .await
        .joined_text();
    assert!(page.contains("Frame from another site"), "{page}");
    // The frame's button: frame at (100, 100), button at (12, 120) inside it, 160x32.
    lab.ok(
        "left_click",
        json!({ "target": { "type": "coordinate", "x": 192, "y": 236 } }),
    )
    .await;
    wait_for_text(&mut lab, "#out", "đã mở giờ làm việc").await;
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn shadow_dom_is_read_and_clicked() {
    let mut lab = Lab::blank(true).await;
    let url = lab.server.url("shadow-dom/index.html");
    lab.ok("navigate", json!({ "url": url })).await;
    let text = lab.ok("get_page_text", json!({})).await.joined_text();
    assert!(text.contains("Bàn phím cơ K87"), "{text}");
    assert!(text.contains("890.000"), "{text}");

    let plus = lab.ref_of("\"Tăng số lượng Bàn phím cơ K87\"").await;
    for _ in 0..2 {
        lab.ok("left_click", json!({ "target": target(&plus) }))
            .await;
    }
    let page = lab
        .ok("read_page", json!({ "filter": "interactive" }))
        .await
        .joined_text();
    assert!(
        page.contains("spinbutton \"Số lượng Bàn phím cơ K87\"") && page.contains("value=\"3\""),
        "{page}"
    );
    lab.click("button \"Thêm vào giỏ\"").await;
    wait_for_text(&mut lab, "#total", "2.670.000").await;

    // A nested shadow root behind a closed <details>.
    let specs: Vec<String> = {
        let page = lab
            .ok("read_page", json!({ "filter": "all" }))
            .await
            .joined_text();
        page.lines()
            .filter(|l| l.contains("Thông số kỹ thuật"))
            .filter_map(|l| find_ref(l, "Thông số"))
            .collect()
    };
    assert_eq!(specs.len(), 3);
    lab.ok("left_click", json!({ "target": target(&specs[1]) }))
        .await;
    let text = lab.ok("get_page_text", json!({})).await.joined_text();
    assert!(text.contains("1 pin AA"), "{text}");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn set_of_mark_numbers_match_the_refs() {
    let features = SessionFeatures {
        set_of_mark: true,
        ..SessionFeatures::default()
    };
    let mut lab = Lab::blank_with(true, features, None).await;
    let url = lab.server.url("lab/index.html");
    lab.ok("navigate", json!({ "url": url })).await;
    let shot = lab.ok("screenshot", json!({})).await;
    assert_eq!(image_of(&shot), Some((1280, 800)));
    let text = shot.joined_text();
    // The legend lists boxes by number; box N is ref_N, so the line repeats the ref.
    let line = text
        .lines()
        .find(|l| l.starts_with('[') && l.contains("\"Hiện kết quả\""))
        .unwrap_or_else(|| panic!("no legend line for the button:\n{text}"));
    let n: String = line[1..].chars().take_while(char::is_ascii_digit).collect();
    let r = lab.ref_of("\"Hiện kết quả\"").await;
    assert_eq!(r, format!("ref_{n}"), "{line}");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn large_viewports_are_scaled_and_coordinates_mapped_back() {
    let mut lab = Lab::blank_with(true, SessionFeatures::default(), Some((1920, 1080))).await;
    let url = lab.server.url("canvas/index.html?fixed");
    lab.ok("navigate", json!({ "url": url })).await;
    let shot = lab.ok("screenshot", json!({})).await;
    let (w, h) = image_of(&shot).unwrap();
    assert!(w < 1920 && h < 1080, "{w}x{h}");
    assert!(u64::from(w) * u64::from(h) <= 1_150_000, "{w}x{h}");
    assert!(
        shot.joined_text().contains(&format!("scaled to {w}x{h}")),
        "{}",
        shot.joined_text()
    );
    // Seat D5: canvas at (700, 500) plus a 1px border; seat centre at (252, 181) inside it.
    let (cx, cy) = (953.0_f64, 682.0_f64);
    let to_image = |x: f64, full: f64, img: u32| (x * f64::from(img) / full).round() as i64;
    let point =
        json!({ "type": "coordinate", "x": to_image(cx, 1920.0, w), "y": to_image(cy, 1080.0, h) });
    lab.ok("left_click", json!({ "target": point })).await;
    lab.click("button \"Giữ ghế đã chọn\"").await;
    wait_for_text(&mut lab, "#result", "Đã giữ ghế D5").await;

    // Zoom gives a sharper look at a region, in the same image coordinates.
    let zoom = lab
        .ok("zoom", json!({ "region": [0, 0, w / 2, h / 2] }))
        .await;
    assert!(image_of(&zoom).is_some());
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn vision_modes_turn_screenshots_off_or_on() {
    let never = SessionFeatures {
        vision: VisionMode::Never,
        ..SessionFeatures::default()
    };
    let mut lab = Lab::blank_with(true, never, None).await;
    let url = lab.server.url("lab/index.html");
    lab.ok("navigate", json!({ "url": url })).await;
    let shot = lab.run("screenshot", json!({})).await;
    assert!(shot.is_error, "{}", shot.joined_text());
    assert!(shot.joined_text().contains("turned off"));
    lab.finish().await;

    let always = SessionFeatures {
        vision: VisionMode::Always,
        ..SessionFeatures::default()
    };
    let mut lab = Lab::blank_with(true, always, None).await;
    let url = lab.server.url("lab/index.html");
    let out = lab.ok("navigate", json!({ "url": url })).await;
    assert!(
        image_of(&out).is_some(),
        "Always mode attaches a screenshot"
    );
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn page_changes_are_listed_after_actions() {
    let features = SessionFeatures {
        page_diff: true,
        ..SessionFeatures::default()
    };
    let mut lab = Lab::blank_with(true, features, None).await;
    let url = lab.server.url("modals/index.html");
    lab.ok("navigate", json!({ "url": url })).await;
    lab.ok("read_page", json!({})).await;
    // Accepting cookies removes the cookie dialog and its buttons.
    let text = lab.click("button \"Chấp nhận\"").await.joined_text();
    assert!(text.contains("Page changes:"), "{text}");
    assert!(text.contains("- dialog \"Cookie\""), "{text}");
    assert!(text.contains("- button \"Từ chối\""), "{text}");
    lab.finish().await;
}

/// Picks elements by fixed rules, in place of a model.
struct FakeFinder;

#[async_trait]
impl rp_core::SemanticFind for FakeFinder {
    async fn pick(&self, query: &str, candidates: &str) -> Result<Vec<String>, String> {
        if query.contains("fail") {
            return Err("model unavailable".into());
        }
        // The candidate list has one element per line, with its ref; pick the mouse's add button
        // by its context, plus a made-up ref that must be dropped.
        let picked = candidates
            .lines()
            .filter(|l| l.contains("Thêm vào giỏ"))
            .filter_map(|l| find_ref(l, "Thêm"))
            .nth(1)
            .into_iter()
            .chain(std::iter::once("ref_9999".to_owned()))
            .collect();
        Ok(picked)
    }
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn semantic_find_uses_the_model_and_falls_back() {
    let features = SessionFeatures {
        finder: Some(Arc::new(FakeFinder)),
        ..SessionFeatures::default()
    };
    let mut lab = Lab::blank_with(true, features, None).await;
    let url = lab.server.url("shadow-dom/index.html");
    lab.ok("navigate", json!({ "url": url })).await;
    let found = lab
        .ok(
            "find",
            json!({ "query": "the button that adds the mouse to the cart" }),
        )
        .await
        .joined_text();
    assert!(found.contains("Thêm vào giỏ"), "{found}");
    assert!(!found.contains("ref_9999"), "{found}");
    assert_eq!(
        found.lines().filter(|l| l.contains("[ref_")).count(),
        1,
        "{found}"
    );

    // The model fails: word matching answers instead.
    let found = lab
        .ok("find", json!({ "query": "fail Thêm vào giỏ" }))
        .await
        .joined_text();
    assert!(found.contains("Thêm vào giỏ"), "{found}");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn fingerprints_follow_what_the_page_shows() {
    let mut lab = Lab::start(true).await;
    let a = lab.session().fingerprint().await.unwrap();
    let b = lab.session().fingerprint().await.unwrap();
    assert_eq!(a, b);
    let name = lab.ref_of("\"Họ tên\"").await;
    lab.ok("left_click", json!({ "target": target(&name) }))
        .await;
    lab.ok("type", json!({ "text": "Lan" })).await;
    let c = lab.session().fingerprint().await.unwrap();
    assert_ne!(a, c, "typing changes the fingerprint");
    lab.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn downloads_are_quarantined_and_limited() {
    let features = SessionFeatures {
        downloads: DownloadLimits {
            max_bytes: 1024 * 1024,
            block_executables: true,
        },
        ..SessionFeatures::default()
    };
    let mut lab = Lab::blank_with(true, features, None).await;
    let url = lab.server.url("downloads/index.html?mb=3");
    lab.ok("navigate", json!({ "url": url })).await;

    // Notes can arrive with the next result.
    async fn notes_after(lab: &mut Lab, button: &str) -> String {
        let mut text = lab.click(button).await.joined_text();
        for _ in 0..4 {
            if text.contains("download") || text.contains("Download") {
                break;
            }
            text.push_str(
                &lab.ok("wait", json!({ "duration": 0.5 }))
                    .await
                    .joined_text(),
            );
        }
        text
    }

    let exe = notes_after(&mut lab, "\"Tải bộ cài (cai-dat.exe)\"").await;
    assert!(exe.contains("\"cai-dat.exe\" was blocked"), "{exe}");
    let big = notes_after(&mut lab, "\"Tải dữ liệu lớn (du-lieu-lon.dat)\"").await;
    assert!(big.contains("larger than the 1 MB limit"), "{big}");

    lab.click("\"Tải báo cáo (bao-cao.csv)\"").await;
    lab.ok("wait", json!({ "duration": 1 })).await;
    // Only the small report stays, saved under its download id in the quarantine folder.
    let files: Vec<(String, u64)> = std::fs::read_dir(&lab.downloads.0)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().unwrap().len(),
            )
        })
        .filter(|(n, _)| !n.ends_with(".crdownload"))
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].1 < 100, "{files:?}");
    lab.finish().await;
}

/// Screenshot + resize + JPEG encode on a 1920x1080 window. The plan's threshold is
/// p95 < 150 ms; it is asserted in release builds only.
#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn screenshot_resize_encode_is_fast() {
    let mut lab = Lab::blank_with(true, SessionFeatures::default(), Some((1920, 1080))).await;
    let url = lab.server.url("lab/large.html");
    lab.ok("navigate", json!({ "url": url })).await;
    lab.ok("screenshot", json!({})).await;
    let mut times = Vec::new();
    for _ in 0..20 {
        let t = std::time::Instant::now();
        let shot = lab.ok("screenshot", json!({})).await;
        times.push(t.elapsed());
        assert!(image_of(&shot).is_some());
    }
    times.sort();
    let p95 = times[(times.len() * 95).div_ceil(100) - 1];
    println!(
        "screenshot+resize+encode 1920x1080: p50 {:?}, p95 {p95:?}",
        times[times.len() / 2]
    );
    if !cfg!(debug_assertions) {
        assert!(p95 < std::time::Duration::from_millis(150), "p95 {p95:?}");
    }
    lab.finish().await;
}

/// Phase 6: the tabs, cookies and localStorage of a session go to another (empty) session,
/// as when a task moves to another worker.
#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_session_snapshot_restores_tabs_cookies_and_storage() {
    let mut lab = Lab::blank(true).await;
    let storage = lab.server.url("lab/storage.html");
    let remember = lab.server.url("lab/remember.html");
    let index = lab.server.url("lab/index.html");
    lab.ok("navigate", json!({ "url": storage })).await;
    lab.ok("navigate", json!({ "url": remember })).await;
    assert_eq!(
        lab.session().text_of("#seen").await.unwrap(),
        "cookie=[who=a] storage=[a]"
    );
    lab.ok("new_tab", json!({})).await;
    lab.ok("navigate", json!({ "url": index })).await;
    lab.ok("switch_tab", json!({ "tab_id": "tab-1" })).await;

    let snap = lab.session().export_state().await.unwrap();
    assert_eq!(snap.tabs, [remember.clone(), index.clone()]);
    assert_eq!(snap.active, Some(0));
    assert!(snap.cookies.iter().any(|c| c["name"] == "who"));
    assert_eq!(snap.local_storage.len(), 1);
    assert!(
        !format!("{snap:?}").contains("who=a"),
        "values stay out of logs"
    );

    // A fresh session knows nothing until the snapshot is restored.
    let mut other = lab
        .browser
        .as_ref()
        .unwrap()
        .new_session(SessionOptions {
            policy: Arc::new(RulePolicy::new(PolicyConfig::load("test").unwrap())),
            approver: lab.approver.clone(),
            download_dir: lab.downloads.0.join("other"),
            features: SessionFeatures::default(),
        })
        .await
        .unwrap();
    other.restore_state(&snap).await.unwrap();
    assert_eq!(other.tab_count(), 2);
    let (url, _) = other.active_page().await.unwrap();
    assert_eq!(url, remember);
    assert_eq!(
        other.text_of("#seen").await.unwrap(),
        "cookie=[who=a] storage=[a]"
    );
    other.close().await;
    lab.finish().await;
}
