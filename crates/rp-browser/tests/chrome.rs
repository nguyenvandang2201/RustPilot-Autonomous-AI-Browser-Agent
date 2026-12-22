//! Integration tests against the local `lab` fixture site. They need a real Chrome:
//!
//! ```sh
//! RP_CHROME_PATH=/path/to/chrome RP_CHROME_NO_SANDBOX=1 cargo nextest run -p rp-browser --run-ignored only
//! ```

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rp_browser::{BatchReport, Browser, ChromeConfig, Session, SessionOptions};
use rp_core::outcome::HALT_TEXT;
use rp_core::{ApprovalRequest, Approver, ContentBlock, StateChange, ToolCall, ToolOutcome};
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
    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.seen.lock().unwrap().push(request.clone());
        self.answer
    }
}

struct Lab {
    server: FixtureServer,
    browser: Option<Browser>,
    session: Option<Session>,
    approver: Arc<FixedApprover>,
    _downloads: tempdir::Dir,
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
        let server = FixtureServer::start(fixtures_dir()).await.unwrap();
        let cfg = ChromeConfig {
            no_sandbox: std::env::var_os("RP_CHROME_NO_SANDBOX").is_some(),
            ..ChromeConfig::default()
        };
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
            })
            .await
            .unwrap();
        Self {
            server,
            browser: Some(browser),
            session: Some(session),
            approver,
            _downloads: downloads,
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
