//! Part 2: baseline measurements on real websites, plus shared helpers.

use std::time::{Duration, Instant};

use anyhow::Context as _;
use chromey::cdp::browser_protocol::accessibility::{AxNode, GetFullAxTreeParams};
use chromey::cdp::browser_protocol::browser::GetVersionParams;
use chromey::cdp::browser_protocol::dom_snapshot::CaptureSnapshotParams;
use chromey::cdp::browser_protocol::emulation::SetDeviceMetricsOverrideParams;
use chromey::cdp::browser_protocol::page::CaptureScreenshotFormat;
use chromey::cdp::browser_protocol::target::{CreateBrowserContextParams, CreateTargetParams};
use chromey::page::ScreenshotParams;
use chromey::{Browser, Page};
use serde::Serialize;

/// The fixed viewport every session uses (see IMPLEMENTATION_PLAN.md, section 4.6).
pub const VIEWPORT: (u32, u32) = (1280, 800);
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Roles that become interactive elements in the agent's page state.
const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "switch",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "slider",
    "spinbutton",
    "listbox",
    "treeitem",
];

/// Visual tokens Claude charges for an image of this size: ceil(w/28) * ceil(h/28).
pub fn image_tokens(width: u32, height: u32) -> u32 {
    width.div_ceil(28) * height.div_ceil(28)
}

/// Pins the page to the 1280x800 viewport at scale 1.
pub async fn set_viewport(page: &Page) -> anyhow::Result<()> {
    page.execute(SetDeviceMetricsOverrideParams::new(
        i64::from(VIEWPORT.0),
        i64::from(VIEWPORT.1),
        1.0,
        false,
    ))
    .await?;
    Ok(())
}

/// DOMSnapshot parameters: the computed styles perception needs, rects and paint order.
pub fn snapshot_params() -> CaptureSnapshotParams {
    let styles = [
        "display",
        "visibility",
        "opacity",
        "cursor",
        "pointer-events",
    ];
    let mut p = CaptureSnapshotParams::new(styles.iter().map(|s| (*s).to_owned()).collect());
    p.include_dom_rects = Some(true);
    p.include_paint_order = Some(true);
    p
}

/// Nearest-rank percentile of an ascending slice.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// p50 and p95 of a cheap browser-level command, in milliseconds.
pub async fn command_latency(browser: &Browser, n: usize) -> anyhow::Result<(f64, f64)> {
    let mut samples = Vec::with_capacity(n);
    for _ in 0..n {
        let start = Instant::now();
        browser.execute(GetVersionParams::default()).await?;
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    Ok((percentile(&samples, 50.0), percentile(&samples, 95.0)))
}

fn ax_str(v: Option<&chromey::cdp::browser_protocol::accessibility::AxValue>) -> Option<&str> {
    v.and_then(|v| v.value.as_ref()).and_then(|v| v.as_str())
}

/// Rough size of the observation the agent would read: one `role "name" [ref_N]` line per
/// visible-to-AT interactive node. Tokens are estimated at 4 characters each, which
/// under-counts Vietnamese text; Phase 1 replaces this with real token counts.
pub fn estimate_observation(nodes: &[AxNode]) -> (usize, usize) {
    let mut chars = 0usize;
    let mut count = 0usize;
    for n in nodes.iter().filter(|n| !n.ignored) {
        let Some(role) = ax_str(n.role.as_ref()) else {
            continue;
        };
        if !INTERACTIVE_ROLES.contains(&role) {
            continue;
        }
        count += 1;
        let name: String = ax_str(n.name.as_ref())
            .unwrap_or("")
            .chars()
            .take(80)
            .collect();
        chars += format!("{role} \"{name}\" [ref_{count}]\n").chars().count();
    }
    (count, chars.div_ceil(4))
}

/// One row of the site table.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SiteRow {
    pub url: String,
    pub load_ms: u128,
    pub ax_ms: u128,
    pub ax_nodes: usize,
    pub ax_json_kb: usize,
    pub snapshot_ms: u128,
    pub dom_nodes: usize,
    pub snapshot_json_kb: usize,
    pub screenshot_ms: u128,
    pub interactive: usize,
    pub est_tokens: usize,
    pub error: Option<String>,
}

/// Opens `url` in a fresh context and records capture times and sizes.
pub async fn measure_site(browser: &mut Browser, url: &str) -> SiteRow {
    let mut row = SiteRow {
        url: url.to_owned(),
        ..SiteRow::default()
    };
    let ctx = match browser
        .create_browser_context(CreateBrowserContextParams::default())
        .await
    {
        Ok(c) => c,
        Err(e) => {
            row.error = Some(format!("context: {e}"));
            return row;
        }
    };
    let result = measure_in_context(browser, &ctx, url, &mut row).await;
    if let Err(e) = result {
        row.error = Some(format!("{e:#}"));
    }
    let _ = browser.dispose_browser_context(ctx).await;
    row
}

async fn measure_in_context(
    browser: &Browser,
    ctx: &chromey::cdp::browser_protocol::browser::BrowserContextId,
    url: &str,
    row: &mut SiteRow,
) -> anyhow::Result<()> {
    let mut target = CreateTargetParams::new("about:blank");
    target.browser_context_id = Some(ctx.clone());
    let page = browser.new_page(target).await?;
    set_viewport(&page).await?;

    let start = Instant::now();
    tokio::time::timeout(LOAD_TIMEOUT, async {
        page.goto(url).await?;
        page.wait_for_navigation().await?;
        anyhow::Ok(())
    })
    .await
    .context("page load timed out")??;
    row.load_ms = start.elapsed().as_millis();
    // Let late scripts settle a little, as the agent's auto-wait would.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let start = Instant::now();
    let ax = page.execute(GetFullAxTreeParams::default()).await?;
    row.ax_ms = start.elapsed().as_millis();
    row.ax_nodes = ax.result.nodes.len();
    row.ax_json_kb = serde_json::to_vec(&ax.result.nodes).map_or(0, |v| v.len() / 1024);
    (row.interactive, row.est_tokens) = estimate_observation(&ax.result.nodes);

    let start = Instant::now();
    let snap = page.execute(snapshot_params()).await?;
    row.snapshot_ms = start.elapsed().as_millis();
    row.dom_nodes = snap
        .result
        .documents
        .iter()
        .map(|d| d.nodes.node_name.as_ref().map_or(0, Vec::len))
        .sum();
    row.snapshot_json_kb = serde_json::to_vec(&snap.result.documents).map_or(0, |v| v.len() / 1024);

    let start = Instant::now();
    page.screenshot(
        ScreenshotParams::builder()
            .format(CaptureScreenshotFormat::Jpeg)
            .quality(75)
            .build(),
    )
    .await?;
    row.screenshot_ms = start.elapsed().as_millis();

    page.close().await?;
    Ok(())
}

/// Chrome memory per open context (Linux only: sums VmRSS of Chrome processes).
// Only Linux measures memory; elsewhere the row is never built.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Serialize)]
pub struct MemoryRow {
    pub contexts: usize,
    pub baseline_mb: f64,
    pub loaded_mb: f64,
    pub per_context_mb: f64,
}

#[cfg(target_os = "linux")]
fn chrome_rss_mb() -> f64 {
    let mut kb = 0u64;
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0.0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(comm) = std::fs::read_to_string(path.join("comm")) else {
            continue;
        };
        if !comm.trim_start().starts_with("chrome") {
            continue;
        }
        let Ok(status) = std::fs::read_to_string(path.join("status")) else {
            continue;
        };
        if let Some(line) = status.lines().find(|l| l.starts_with("VmRSS:")) {
            kb += line
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    kb as f64 / 1024.0
}

/// Loads up to five sites, each in its own context, and reports the RSS added per context.
/// RSS double-counts shared pages, so treat the result as an upper bound.
#[cfg(target_os = "linux")]
pub async fn memory_per_context(browser: &mut Browser, sites: &[String]) -> Option<MemoryRow> {
    let baseline = chrome_rss_mb();
    let mut open = Vec::new();
    for url in sites.iter().take(5) {
        let Ok(ctx) = browser
            .create_browser_context(CreateBrowserContextParams::default())
            .await
        else {
            continue;
        };
        let mut target = CreateTargetParams::new("about:blank");
        target.browser_context_id = Some(ctx.clone());
        if let Ok(page) = browser.new_page(target).await {
            let _ = set_viewport(&page).await;
            let _ = tokio::time::timeout(LOAD_TIMEOUT, async {
                let _ = page.goto(url.as_str()).await;
                let _ = page.wait_for_navigation().await;
            })
            .await;
            open.push((ctx, page));
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let loaded = chrome_rss_mb();
    let contexts = open.len();
    for (ctx, page) in open {
        let _ = page.close().await;
        let _ = browser.dispose_browser_context(ctx).await;
    }
    (contexts > 0).then(|| MemoryRow {
        contexts,
        baseline_mb: baseline,
        loaded_mb: loaded,
        per_context_mb: (loaded - baseline) / contexts as f64,
    })
}

#[cfg(not(target_os = "linux"))]
pub async fn memory_per_context(_browser: &mut Browser, _sites: &[String]) -> Option<MemoryRow> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_tokens_match_the_plan() {
        assert_eq!(image_tokens(1280, 800), 1334);
        assert_eq!(image_tokens(28, 28), 1);
        assert_eq!(image_tokens(29, 1), 2);
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&v, 50.0), 50.0);
        assert_eq!(percentile(&v, 95.0), 95.0);
        assert_eq!(percentile(&[], 50.0), 0.0);
        assert_eq!(percentile(&[7.0], 95.0), 7.0);
    }
}
