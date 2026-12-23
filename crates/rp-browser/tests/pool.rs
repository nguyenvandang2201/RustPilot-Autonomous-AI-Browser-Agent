//! The browser pool against a real Chrome: lease time, capacity, contexts given back,
//! isolation between leases, memory per session and restarts.
//!
//! ```sh
//! RP_CHROME_PATH=/path/to/chrome RP_CHROME_NO_SANDBOX=1 cargo nextest run -p rp-browser --test pool --run-ignored only
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rp_browser::{BrowserPool, ChromeConfig, PoolConfig, SessionFeatures, SessionOptions};
use rp_core::{ApprovalAnswer, ApprovalRequest, Approver, ToolCall};
use rp_policy::{PolicyConfig, RulePolicy};
use rp_testkit::{FixtureServer, fixtures_dir};
use serde_json::json;

struct Deny;

#[async_trait]
impl Approver for Deny {
    async fn approve(&self, _: &ApprovalRequest) -> ApprovalAnswer {
        ApprovalAnswer::of(false)
    }
}

fn options(downloads: &std::path::Path) -> SessionOptions {
    SessionOptions {
        policy: Arc::new(RulePolicy::new(PolicyConfig::load("test").unwrap())),
        approver: Arc::new(Deny),
        download_dir: downloads.to_path_buf(),
        features: SessionFeatures::default(),
    }
}

fn config(browsers: usize, contexts: usize) -> PoolConfig {
    PoolConfig {
        chrome: ChromeConfig {
            no_sandbox: std::env::var_os("RP_CHROME_NO_SANDBOX").is_some(),
            ..ChromeConfig::default()
        },
        browsers,
        contexts_per_browser: contexts,
        max_memory_mb: Some(4096),
        lease_timeout: Duration::from_secs(10),
    }
}

fn call(name: &str, input: serde_json::Value) -> ToolCall {
    ToolCall {
        id: format!("toolu_{name}"),
        name: name.into(),
        input,
        toolset: Some("browser".into()),
    }
}

/// A timing target of the plan. Enforced as is with `RP_PERF_STRICT=1` (a quiet machine);
/// otherwise three times looser, so shared CI runners do not fail at random.
fn target(d: Duration) -> Duration {
    if std::env::var_os("RP_PERF_STRICT").is_some() {
        d
    } else {
        d * 3
    }
}

fn percentile(mut v: Vec<Duration>, p: usize) -> Duration {
    v.sort();
    v[(v.len() * p / 100).min(v.len() - 1)]
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn warm_leases_are_fast_bounded_and_given_back() {
    let server = FixtureServer::start(fixtures_dir()).await.unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let pool = BrowserPool::start(config(2, 4)).await.unwrap();
    assert_eq!(pool.stats().capacity, 8);

    // Warm-up, then 40 leases one after another, each loading a page.
    pool.lease(options(downloads.path()))
        .await
        .unwrap()
        .release()
        .await;
    let mut times = Vec::new();
    for _ in 0..40 {
        let started = Instant::now();
        let mut lease = pool.lease(options(downloads.path())).await.unwrap();
        times.push(started.elapsed());
        let r = lease
            .run_batch(&[call(
                "navigate",
                json!({"url": server.url("lab/index.html")}),
            )])
            .await;
        assert!(!r.outcomes[0].is_error, "{:?}", r.outcomes[0]);
        lease.release().await;
    }
    let (p50, p95) = (percentile(times.clone(), 50), percentile(times, 95));
    eprintln!("lease (warm): p50 {p50:?}, p95 {p95:?}");
    assert!(p95 < target(Duration::from_millis(150)), "p95 {p95:?}");
    assert_eq!(pool.stats().open_contexts, 0);

    // Capacity: 8 at once; the 9th waits and gives up after the timeout.
    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(pool.lease(options(downloads.path())).await.unwrap());
    }
    assert_eq!(pool.stats().open_contexts, 8);
    let short = BrowserPool::start(PoolConfig {
        lease_timeout: Duration::from_millis(200),
        ..config(1, 1)
    })
    .await
    .unwrap();
    let first = short.lease(options(downloads.path())).await.unwrap();
    assert!(
        short.lease(options(downloads.path())).await.is_err(),
        "over capacity"
    );
    drop(first);
    // A dropped lease is closed in the background and its slot comes back.
    let again = tokio::time::timeout(
        Duration::from_secs(5),
        short.lease(options(downloads.path())),
    )
    .await
    .expect("slot came back")
    .unwrap();
    again.release().await;
    short.shutdown().await;

    // Dropping leases (a task that panicked or was cancelled) gives the contexts back too.
    drop(held);
    let t0 = Instant::now();
    while pool.stats().open_contexts > 0 {
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", pool.stats());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pool.shutdown().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn leases_do_not_share_cookies_or_storage() {
    let server = FixtureServer::start(fixtures_dir()).await.unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let pool = BrowserPool::start(config(1, 2)).await.unwrap();
    let url = server.url("lab/storage.html");

    // The page shows what it finds, then stores `who=a` in a cookie and in localStorage.
    let text = |r: rp_browser::BatchReport| r.outcomes.last().unwrap().joined_text();
    let read = |url: &str| {
        vec![
            call("navigate", json!({"url": url})),
            call("get_page_text", json!({})),
        ]
    };
    let mut a = pool.lease(options(downloads.path())).await.unwrap();
    let first = text(a.run_batch(&read(&url)).await);
    assert!(first.contains("cookie=[] storage=[null]"), "{first}");
    let again = text(a.run_batch(&read(&url)).await);
    assert!(again.contains("cookie=[who=a] storage=[a]"), "{again}");
    a.release().await;

    let mut b = pool.lease(options(downloads.path())).await.unwrap();
    let fresh = text(b.run_batch(&read(&url)).await);
    assert!(
        fresh.contains("cookie=[] storage=[null]"),
        "a new lease starts clean: {fresh}"
    );
    b.release().await;
    pool.shutdown().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn eight_sessions_stay_under_300_mb_each() {
    let server = FixtureServer::start(fixtures_dir()).await.unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let pool = BrowserPool::start(config(2, 4)).await.unwrap();
    let pages = [
        "shop/index.html",
        "tables/index.html",
        "search/index.html",
        "lab/index.html",
    ];
    let mut held = Vec::new();
    for i in 0..8 {
        let mut l = pool.lease(options(downloads.path())).await.unwrap();
        let r = l
            .run_batch(&[call(
                "navigate",
                json!({"url": server.url(pages[i % pages.len()])}),
            )])
            .await;
        assert!(!r.outcomes[0].is_error);
        held.push(l);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let Some(chrome_mb) = pool
        .memory_mb()
        .await
        .into_iter()
        .collect::<Option<Vec<u64>>>()
        .map(|v| v.iter().sum::<u64>())
    else {
        eprintln!("memory is only measured on Linux");
        return;
    };
    let own_mb = rp_browser::process_memory_mb(std::process::id()).unwrap_or(0);
    let per_session = (chrome_mb + own_mb) / 8;
    eprintln!(
        "8 sessions: Chrome {chrome_mb} MB, RustPilot {own_mb} MB, {per_session} MB per session"
    );
    assert!(per_session < 300, "{per_session} MB per session");
    drop(held);
    pool.shutdown().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_retired_browser_is_restarted_when_its_last_lease_ends() {
    let downloads = tempfile::tempdir().unwrap();
    let pool = BrowserPool::start(config(1, 2)).await.unwrap();
    let lease = pool.lease(options(downloads.path())).await.unwrap();
    lease.retire_browser().await;
    lease.release().await;
    let t0 = Instant::now();
    while pool.stats().restarts == 0 {
        assert!(t0.elapsed() < Duration::from_secs(20), "no restart");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let l = pool.lease(options(downloads.path())).await.unwrap();
    l.release().await;
    assert_eq!(pool.stats().open_contexts, 0);
    pool.shutdown().await;
}

/// The soak of the plan: 20 sessions at once for `RP_SOAK_SECS` seconds (10 by default; the
/// acceptance run is 7200). Contexts open never exceed the sessions running and all are
/// given back; no lease or page waits forever; Chrome's memory stays bounded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH); RP_SOAK_SECS sets the length"]
async fn twenty_parallel_sessions_soak_without_leaks_or_deadlocks() {
    const WORKERS: usize = 20;
    let secs: u64 = std::env::var("RP_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let server = Arc::new(FixtureServer::start(fixtures_dir()).await.unwrap());
    let downloads = tempfile::tempdir().unwrap();
    let pool = BrowserPool::start(config(4, 5)).await.unwrap();
    let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stop_at = Instant::now() + Duration::from_secs(secs);
    let pages = [
        "lab/index.html",
        "research/stats.html",
        "research/port.html",
        "shop/index.html",
    ];

    let mut workers = Vec::new();
    for w in 0..WORKERS {
        let pool = pool.clone();
        let server = Arc::clone(&server);
        let running = Arc::clone(&running);
        let downloads = downloads.path().to_path_buf();
        workers.push(tokio::spawn(async move {
            let mut rounds = 0u64;
            while Instant::now() < stop_at {
                let mut lease =
                    tokio::time::timeout(Duration::from_secs(60), pool.lease(options(&downloads)))
                        .await
                        .expect("a lease waited a minute: deadlock")
                        .unwrap();
                running.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let page = pages[(w + rounds as usize) % pages.len()];
                let r = tokio::time::timeout(
                    Duration::from_secs(60),
                    lease.run_batch(&[
                        call("navigate", json!({"url": server.url(page)})),
                        call("get_page_text", json!({})),
                    ]),
                )
                .await
                .expect("a page took a minute: deadlock");
                assert!(r.outcomes.iter().all(|o| !o.is_error), "{:?}", r.outcomes);
                running.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                // Every few rounds a lease is dropped instead of released.
                if rounds % 5 == 4 {
                    drop(lease);
                } else {
                    lease.release().await;
                }
                rounds += 1;
            }
            rounds
        }));
    }

    // Watches the pool while the workers run.
    let mut peak_mb = 0u64;
    let mut first_mb = None;
    while Instant::now() < stop_at {
        let stats = pool.stats();
        assert!(
            stats.open_contexts <= WORKERS,
            "{} contexts open for {WORKERS} sessions",
            stats.open_contexts
        );
        let mb: u64 = pool.memory_mb().await.into_iter().flatten().sum();
        first_mb.get_or_insert(mb);
        peak_mb = peak_mb.max(mb);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let mut rounds = 0;
    for w in workers {
        rounds += tokio::time::timeout(Duration::from_secs(120), w)
            .await
            .expect("a worker did not finish: deadlock")
            .unwrap();
    }
    // Dropped leases are closed in the background.
    let start = Instant::now();
    while pool.stats().open_contexts > 0 && start.elapsed() < Duration::from_secs(10) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let stats = pool.stats();
    eprintln!(
        "soak {secs} s: {rounds} sessions, Chrome {} MB at first, {peak_mb} MB at peak, {} restarts",
        first_mb.unwrap_or(0),
        stats.restarts
    );
    assert_eq!(stats.open_contexts, 0, "contexts left open");
    assert!(rounds >= WORKERS as u64, "{rounds} sessions");
    // Bounded: four processes stay under their restart threshold (4 GB each) on average.
    assert!(peak_mb < 4 * 4096, "{peak_mb} MB");
    pool.shutdown().await;
}
