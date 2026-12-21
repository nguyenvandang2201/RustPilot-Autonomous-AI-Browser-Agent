//! Phase 0 spike: checks the Chrome DevTools Protocol capabilities RustPilot depends on and
//! records baseline numbers.
//!
//! Part 1 (`capabilities`) runs against a local test page and needs no network:
//! isolated browser contexts, navigation, accessibility tree + DOM snapshot, screenshots,
//! mouse input and Unicode text input, screencast frames, and the dialog / new tab / download
//! events.
//!
//! Part 2 (`sites`) loads real websites and measures capture times and sizes.
//!
//! ```sh
//! cargo run -p spike-cdp --release -- --chrome /path/to/chrome            # both parts
//! cargo run -p spike-cdp --release -- --chrome /path/to/chrome --no-sites # part 1 only
//! ```

mod checks;
mod measure;
mod report;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use chromey::{Browser, BrowserConfig};
use clap::Parser;
use futures::StreamExt as _;

/// Default sites for the baseline: global and Vietnamese, light and heavy pages.
const DEFAULT_SITES: &[&str] = &[
    "https://example.com",
    "https://en.wikipedia.org/wiki/Rust_(programming_language)",
    "https://github.com/rust-lang/rust",
    "https://news.ycombinator.com",
    "https://docs.rs/tokio/latest/tokio/",
    "https://developer.mozilla.org/en-US/docs/Web/HTML",
    "https://www.bbc.com/news",
    "https://vnexpress.net",
    "https://tuoitre.vn",
    "https://www.thegioididong.com",
];

#[derive(Debug, Parser)]
#[command(about = "CDP capability spike and baseline measurements")]
struct Args {
    /// Chrome or Chromium executable (default: $RP_CHROME_PATH).
    #[arg(long, env = "RP_CHROME_PATH")]
    chrome: PathBuf,
    /// Disable Chrome's sandbox (needed when running as root or on CI runners
    /// that block user namespaces). Never use this outside a container or VM.
    #[arg(long, env = "RP_CHROME_NO_SANDBOX")]
    no_sandbox: bool,
    /// Show the browser window.
    #[arg(long)]
    headful: bool,
    /// Skip part 2 (real websites).
    #[arg(long)]
    no_sites: bool,
    /// Sites to measure, comma separated (default: a built-in list of 10).
    #[arg(long, value_delimiter = ',')]
    sites: Vec<String>,
    /// Folder for the report and downloads.
    #[arg(long, default_value = "spikes/cdp/out")]
    out: PathBuf,
}

/// A running Chrome with its own throwaway profile.
pub struct Session {
    pub browser: Browser,
    handler: tokio::task::JoinHandle<()>,
    profile: PathBuf,
}

impl Session {
    /// Closes Chrome, waits for it to exit and deletes the profile folder.
    pub async fn shutdown(mut self) {
        let _ = self.browser.close().await;
        let _ = tokio::time::timeout(Duration::from_secs(10), self.browser.wait()).await;
        self.handler.abort();
        if let Err(e) = std::fs::remove_dir_all(&self.profile) {
            eprintln!(
                "warning: could not delete the profile {}: {e}",
                self.profile.display()
            );
        }
    }
}

/// Launches Chrome with a fixed 1280x800 window and drives its event handler in the background.
///
/// Every launch gets a fresh profile folder. Without one, chromey falls back to a fixed, shared
/// `chromey-runner` folder in the temp directory that is reused between runs and never deleted.
pub async fn launch(
    chrome: &std::path::Path,
    no_sandbox: bool,
    headful: bool,
) -> anyhow::Result<Session> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let profile =
        std::env::temp_dir().join(format!("rustpilot-spike-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&profile).context("creating the profile folder")?;
    let mut builder = BrowserConfig::builder()
        .chrome_executable(chrome)
        .user_data_dir(&profile)
        .window_size(measure::VIEWPORT.0, measure::VIEWPORT.1)
        .launch_timeout(Duration::from_secs(30))
        .request_timeout(Duration::from_secs(30));
    if no_sandbox {
        builder = builder.no_sandbox();
    }
    if headful {
        builder = builder.with_head();
    }
    let config = builder
        .build()
        .map_err(|e| anyhow!("invalid browser config: {e}"))?;
    let (browser, mut handler) = Browser::launch(config).await.context("launching Chrome")?;
    let handler = tokio::spawn(async move {
        while let Some(event) = handler.next().await {
            if event.is_err() {
                // Errors on single messages are not fatal for the spike; keep driving.
                continue;
            }
        }
    });
    Ok(Session {
        browser,
        handler,
        profile,
    })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    std::fs::create_dir_all(&args.out).context("creating the output folder")?;

    let mut session = launch(&args.chrome, args.no_sandbox, args.headful).await?;
    let browser = &mut session.browser;
    let version = browser
        .version()
        .await
        .map(|v| v.product)
        .unwrap_or_default();
    println!("Browser: {version}");

    let capabilities = checks::run_all(browser, &args.out).await;
    for c in &capabilities {
        println!(
            "[{}] {:<28} {}",
            if c.ok { " OK " } else { "FAIL" },
            c.name,
            c.detail
        );
    }

    let latency = measure::command_latency(browser, 50).await?;
    println!(
        "CDP round trip (Browser.getVersion x50): p50 {:.2} ms, p95 {:.2} ms",
        latency.0, latency.1
    );

    let sites: Vec<String> = if args.no_sites {
        Vec::new()
    } else if args.sites.is_empty() {
        DEFAULT_SITES.iter().map(|s| (*s).to_owned()).collect()
    } else {
        args.sites.clone()
    };
    let mut rows = Vec::new();
    for url in &sites {
        let row = measure::measure_site(browser, url).await;
        match &row.error {
            None => println!(
                "{url}: load {} ms, AX {} ms ({} nodes), snapshot {} ms ({} nodes), shot {} ms, ~{} tokens",
                row.load_ms,
                row.ax_ms,
                row.ax_nodes,
                row.snapshot_ms,
                row.dom_nodes,
                row.screenshot_ms,
                row.est_tokens
            ),
            Some(e) => println!("{url}: FAILED {e}"),
        }
        rows.push(row);
    }
    let memory = if sites.is_empty() {
        None
    } else {
        measure::memory_per_context(browser, &sites).await
    };

    let report = report::Report {
        browser: version,
        capabilities,
        latency_ms: latency,
        sites: rows,
        memory,
    };
    let path = report::write(&report, &args.out)?;
    println!("Report written to {}", path.display());

    session.shutdown().await;
    if report.capabilities.iter().all(|c| c.ok) {
        Ok(())
    } else {
        Err(anyhow!("some capability checks failed"))
    }
}
