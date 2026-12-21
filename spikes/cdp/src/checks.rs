//! Part 1: capability checks against a local test page (no network needed).

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, ensure};
use chromey::cdp::browser_protocol::accessibility::GetFullAxTreeParams;
use chromey::cdp::browser_protocol::browser::{
    BrowserContextId, EventDownloadWillBegin, SetDownloadBehaviorBehavior,
    SetDownloadBehaviorParams,
};
use chromey::cdp::browser_protocol::input::{
    DispatchMouseEventParams, DispatchMouseEventType, InsertTextParams, MouseButton,
};
use chromey::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, EventJavascriptDialogOpening, EventScreencastFrame,
    HandleJavaScriptDialogParams, ScreencastFrameAckParams, StartScreencastFormat,
    StartScreencastParams, StopScreencastParams,
};
use chromey::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams, EventTargetCreated,
};
use chromey::page::ScreenshotParams;
use chromey::{Browser, Page};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};

use crate::measure;

/// Vietnamese text with combining-heavy characters, typed through `Input.insertText`.
pub const VIETNAMESE: &str = "Xin chào, Việt Nam! Tiếng Việt có dấu: ắ ằ ẳ ẵ ặ, ượ, đ";

const EVENT_TIMEOUT: Duration = Duration::from_secs(8);

/// The local test page: a text area, a button that opens a dialog, a button that opens a tab,
/// a download link and an animation (so the screencast has frames to send).
fn test_page() -> String {
    let html = r#"<!doctype html><html lang="vi"><head><meta charset="utf-8"><title>RustPilot spike</title>
<style>body{font:16px sans-serif;margin:40px} #box{width:80px;height:80px;background:#c00}</style></head>
<body><h1>RustPilot CDP spike</h1>
<label for="t">Ghi chú</label><br><textarea id="t" rows="3" cols="60"></textarea><br><br>
<button id="alert" onclick="alert('xin chào')">Hiện hộp thoại</button>
<button id="popup" onclick="window.open('about:blank', '_blank')">Mở tab mới</button>
<a id="dl" href="data:text/plain;charset=utf-8,hello%20rustpilot" download="rustpilot.txt">Tải tệp</a>
<div id="box"></div>
<script>let h=0;setInterval(()=>{h=(h+30)%360;document.getElementById('box').style.background=`hsl(${h} 80% 50%)`},50)</script>
</body></html>"#;
    format!("data:text/html;charset=utf-8,{}", urlencode(html))
}

/// Minimal percent-encoding for a data: URL.
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Result of one capability check.
#[derive(Debug, Clone, Serialize)]
pub struct Capability {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

fn record(name: &'static str, result: anyhow::Result<String>) -> Capability {
    match result {
        Ok(detail) => Capability {
            name,
            ok: true,
            detail,
        },
        Err(e) => Capability {
            name,
            ok: false,
            detail: format!("{e:#}"),
        },
    }
}

/// Runs every capability check; a failing check does not stop the others.
pub async fn run_all(browser: &mut Browser, out: &Path) -> Vec<Capability> {
    let mut results = Vec::new();

    let setup = open_isolated(browser).await;
    let (page, ctx, context_detail) = match setup {
        Ok(v) => v,
        Err(e) => {
            results.push(record("1. isolated context", Err(e)));
            return results;
        }
    };
    results.push(record("1. isolated context", Ok(context_detail)));
    results.push(record("2. navigate + lifecycle", navigate(&page).await));
    results.push(record("3. AX tree + DOM snapshot", capture(&page).await));
    results.push(record("4. screenshots 1280x800", screenshots(&page).await));
    results.push(record("5. mouse + Vietnamese input", input(&page).await));
    results.push(record("6a. screencast frames", screencast(&page).await));
    results.push(record("6b. dialog event", dialog(&page).await));
    results.push(record("6c. new tab event", new_tab(browser, &page).await));
    results.push(record(
        "6d. download event",
        download(browser, &page, &ctx, out).await,
    ));
    let _ = page.close().await;
    let _ = browser.dispose_browser_context(ctx).await;
    results
}

/// Opens two browser contexts and a page in the first one.
async fn open_isolated(browser: &mut Browser) -> anyhow::Result<(Page, BrowserContextId, String)> {
    let a = browser
        .create_browser_context(CreateBrowserContextParams::default())
        .await?;
    let b = browser
        .create_browser_context(CreateBrowserContextParams::default())
        .await?;
    ensure!(a != b, "two contexts got the same id");
    let mut target = CreateTargetParams::new("about:blank");
    target.browser_context_id = Some(a.clone());
    let page = browser
        .new_page(target)
        .await
        .context("opening a page in the context")?;
    measure::set_viewport(&page).await?;
    let _ = browser.dispose_browser_context(b).await;
    let detail = format!(
        "contexts {} and {} are distinct",
        short(a.inner()),
        "(second disposed)"
    );
    Ok((page, a, detail))
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

async fn navigate(page: &Page) -> anyhow::Result<String> {
    let start = Instant::now();
    page.goto(test_page()).await?;
    page.wait_for_navigation().await?;
    let title = page.get_title().await?.unwrap_or_default();
    ensure!(title == "RustPilot spike", "unexpected title {title:?}");
    Ok(format!(
        "loaded in {} ms, title {title:?}",
        start.elapsed().as_millis()
    ))
}

async fn capture(page: &Page) -> anyhow::Result<String> {
    let start = Instant::now();
    let ax = page.execute(GetFullAxTreeParams::default()).await?;
    let ax_ms = start.elapsed().as_millis();
    let has_textbox = ax.result.nodes.iter().any(|n| {
        n.role
            .as_ref()
            .and_then(|r| r.value.as_ref())
            .is_some_and(|v| v == "textbox")
    });
    ensure!(has_textbox, "the AX tree has no textbox");

    let start = Instant::now();
    let snap = page.execute(measure::snapshot_params()).await?;
    let snap_ms = start.elapsed().as_millis();
    let nodes: usize = snap
        .result
        .documents
        .iter()
        .map(|d| d.nodes.node_name.as_ref().map_or(0, Vec::len))
        .sum();
    ensure!(nodes > 10, "DOM snapshot is too small ({nodes} nodes)");
    let clickable = snap
        .result
        .documents
        .iter()
        .map(|d| d.nodes.is_clickable.as_ref().map_or(0, |c| c.index.len()))
        .sum::<usize>();
    ensure!(
        clickable >= 3,
        "expected the buttons and link to be marked clickable, got {clickable}"
    );
    Ok(format!(
        "AX {} nodes in {ax_ms} ms; DOMSnapshot {nodes} nodes ({clickable} clickable) in {snap_ms} ms",
        ax.result.nodes.len()
    ))
}

/// Returns (width, height) from a PNG header.
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w, h))
}

async fn screenshots(page: &Page) -> anyhow::Result<String> {
    let start = Instant::now();
    let jpeg = page
        .screenshot(
            ScreenshotParams::builder()
                .format(CaptureScreenshotFormat::Jpeg)
                .quality(75)
                .build(),
        )
        .await?;
    let jpeg_ms = start.elapsed().as_millis();
    ensure!(jpeg.starts_with(&[0xFF, 0xD8]), "not a JPEG");
    let start = Instant::now();
    let png = page
        .screenshot(
            ScreenshotParams::builder()
                .format(CaptureScreenshotFormat::Png)
                .build(),
        )
        .await?;
    let png_ms = start.elapsed().as_millis();
    let (w, h) = png_size(&png).context("not a PNG")?;
    ensure!(
        (w, h) == measure::VIEWPORT,
        "viewport is {w}x{h}, expected 1280x800"
    );
    Ok(format!(
        "JPEG {} KB in {jpeg_ms} ms, PNG {} KB in {png_ms} ms, {w}x{h} = {} image tokens",
        jpeg.len() / 1024,
        png.len() / 1024,
        measure::image_tokens(w, h)
    ))
}

#[derive(Deserialize)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

async fn center_of(page: &Page, id: &str) -> anyhow::Result<(f64, f64)> {
    let js = format!("JSON.stringify(document.getElementById('{id}').getBoundingClientRect())");
    let json: String = page.evaluate(js).await?.into_value()?;
    let r: Rect = serde_json::from_str(&json)?;
    Ok((r.x + r.width / 2.0, r.y + r.height / 2.0))
}

async fn click(page: &Page, id: &str) -> anyhow::Result<()> {
    let (x, y) = center_of(page, id).await?;
    for kind in [
        DispatchMouseEventType::MousePressed,
        DispatchMouseEventType::MouseReleased,
    ] {
        let mut p = DispatchMouseEventParams::new(kind, x, y);
        p.button = Some(MouseButton::Left);
        p.click_count = Some(1);
        page.execute(p).await?;
    }
    Ok(())
}

async fn input(page: &Page) -> anyhow::Result<String> {
    click(page, "t").await?;
    let focused: String = page
        .evaluate("document.activeElement.id")
        .await?
        .into_value()?;
    ensure!(
        focused == "t",
        "the mouse click did not focus the text area (focus: {focused:?})"
    );
    page.execute(InsertTextParams::new(VIETNAMESE)).await?;
    let value: String = page
        .evaluate("document.getElementById('t').value")
        .await?
        .into_value()?;
    ensure!(
        value == VIETNAMESE,
        "typed {VIETNAMESE:?} but the field holds {value:?}"
    );
    Ok(format!(
        "click focused the field; {} characters typed and read back exactly",
        VIETNAMESE.chars().count()
    ))
}

async fn screencast(page: &Page) -> anyhow::Result<String> {
    let mut frames = page.event_listener::<EventScreencastFrame>().await?;
    let params = StartScreencastParams {
        format: Some(StartScreencastFormat::Jpeg),
        quality: Some(60),
        max_width: Some(1280),
        every_nth_frame: Some(1),
        ..StartScreencastParams::default()
    };
    page.execute(params).await?;

    let start = Instant::now();
    let mut count = 0usize;
    let mut bytes = 0usize;
    let window = Duration::from_secs(2);
    while start.elapsed() < window {
        let next =
            tokio::time::timeout(window.saturating_sub(start.elapsed()), frames.next()).await;
        let Ok(Some(frame)) = next else { break };
        bytes += AsRef::<[u8]>::as_ref(&frame.data).len();
        count += 1;
        page.execute(ScreencastFrameAckParams::new(frame.session_id))
            .await?;
    }
    page.execute(StopScreencastParams::default()).await?;
    ensure!(count >= 3, "only {count} frames in 2 s");
    let secs = start.elapsed().as_secs_f64();
    Ok(format!(
        "{count} frames in {secs:.1} s ({:.1} fps, avg {} KB)",
        count as f64 / secs,
        bytes / count / 1024
    ))
}

async fn dialog(page: &Page) -> anyhow::Result<String> {
    let mut dialogs = page
        .event_listener::<EventJavascriptDialogOpening>()
        .await?;
    // `alert()` blocks Input.dispatchMouseEvent until the dialog is closed, so the click
    // and the dialog handling must run concurrently. The agent's input layer must do the same.
    let handle = async {
        let event = tokio::time::timeout(EVENT_TIMEOUT, dialogs.next())
            .await
            .map_err(|_| anyhow!("no dialog event within {EVENT_TIMEOUT:?}"))?
            .context("event stream closed")?;
        page.execute(HandleJavaScriptDialogParams::new(true))
            .await?;
        anyhow::Ok(event)
    };
    let (clicked, handled) = tokio::join!(click(page, "alert"), handle);
    let event = handled?;
    clicked.context("the click did not complete after the dialog closed")?;
    ensure!(
        event.message == "xin chào",
        "unexpected dialog text {:?}",
        event.message
    );
    Ok(format!("alert {:?} seen and dismissed", event.message))
}

async fn new_tab(browser: &Browser, page: &Page) -> anyhow::Result<String> {
    let mut created = browser.event_listener::<EventTargetCreated>().await?;
    click(page, "popup").await?;
    let deadline = Instant::now() + EVENT_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = tokio::time::timeout(left, created.next())
            .await
            .map_err(|_| anyhow!("no new page target within {EVENT_TIMEOUT:?}"))?
            .context("event stream closed")?;
        if event.target_info.r#type == "page" && event.target_info.opener_id.is_some() {
            return Ok(format!(
                "new tab {} opened by the page",
                short(event.target_info.target_id.inner())
            ));
        }
    }
}

async fn download(
    browser: &Browser,
    page: &Page,
    ctx: &BrowserContextId,
    out: &Path,
) -> anyhow::Result<String> {
    let dir = out.join("downloads");
    std::fs::create_dir_all(&dir)?;
    let dir = std::fs::canonicalize(&dir)?;
    let mut params = SetDownloadBehaviorParams::new(SetDownloadBehaviorBehavior::AllowAndName);
    params.download_path = Some(dir.display().to_string());
    params.events_enabled = Some(true);
    params.browser_context_id = Some(ctx.clone());
    browser.execute(params).await?;
    let mut begins = browser.event_listener::<EventDownloadWillBegin>().await?;
    click(page, "dl").await?;
    let event = tokio::time::timeout(EVENT_TIMEOUT, begins.next())
        .await
        .map_err(|_| anyhow!("no download event within {EVENT_TIMEOUT:?}"))?
        .context("event stream closed")?;
    ensure!(
        event.suggested_filename == "rustpilot.txt",
        "unexpected file {:?}",
        event.suggested_filename
    );
    Ok(format!(
        "download {:?} started into a quarantine folder",
        event.suggested_filename
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_header_is_parsed() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&1280u32.to_be_bytes());
        png.extend_from_slice(&800u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1280, 800)));
        assert_eq!(png_size(b"not a png at all, sorry!"), None);
    }

    #[test]
    fn urlencode_keeps_unreserved_and_escapes_the_rest() {
        assert_eq!(urlencode("a-b_c.d~"), "a-b_c.d~");
        assert_eq!(urlencode("<a b>"), "%3Ca%20b%3E");
        assert_eq!(urlencode("à"), "%C3%A0");
    }

    /// Runs part 1 against a real browser. Needs Chrome: set RP_CHROME_PATH
    /// (and RP_CHROME_NO_SANDBOX=1 on CI runners).
    #[tokio::test]
    #[ignore = "requires Chrome (set RP_CHROME_PATH)"]
    async fn capabilities_with_real_chrome() {
        let chrome = std::env::var("RP_CHROME_PATH").expect("RP_CHROME_PATH");
        let no_sandbox =
            std::env::var("RP_CHROME_NO_SANDBOX").is_ok_and(|v| v == "1" || v == "true");
        let mut session = crate::launch(Path::new(&chrome), no_sandbox, false)
            .await
            .unwrap();
        let out = std::env::temp_dir().join(format!("rp-spike-cdp-{}", std::process::id()));
        let results = run_all(&mut session.browser, &out).await;
        session.shutdown().await;
        let failed: Vec<_> = results.iter().filter(|c| !c.ok).collect();
        assert!(failed.is_empty(), "failed checks: {failed:#?}");
        let _ = std::fs::remove_dir_all(out);
    }
}
