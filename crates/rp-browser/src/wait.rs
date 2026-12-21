//! Auto-wait after an action: navigation, then network quiet, then DOM quiet.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chromey::cdp::js_protocol::runtime::EvaluateParams;

use crate::tab::Tab;

/// Upper bound for one settle.
pub(crate) const SETTLE_BUDGET: Duration = Duration::from_secs(10);
const NETWORK_QUIET: Duration = Duration::from_millis(500);
const NETWORK_MAX: Duration = Duration::from_secs(5);
const DOM_QUIET_MS: u64 = 300;
const DOM_MAX_MS: u64 = 2500;

async fn ready_state(tab: &Tab) -> Option<String> {
    let r = tab
        .page
        .evaluate_expression(EvaluateParams::new("document.readyState"))
        .await
        .ok()?;
    r.into_value::<String>().ok()
}

/// Waits until the tab is settled after an action that may have changed it.
///
/// `navigations_before` is the tab's navigation count before the action. The wait ends early
/// once `alive` turns false (Chrome is gone).
pub(crate) async fn settle(tab: &Tab, navigations_before: u64, alive: &AtomicBool) {
    let running = || alive.load(Ordering::SeqCst);
    let start = Instant::now();
    let deadline = start + SETTLE_BUDGET;
    // Some clicks start a navigation a tick later.
    tokio::time::sleep(Duration::from_millis(120)).await;

    // 1. Navigation: wait for the new document to finish loading.
    if tab.watch.navigations.load(Ordering::SeqCst) != navigations_before
        || ready_state(tab).await.as_deref() != Some("complete")
    {
        while running() && Instant::now() < deadline {
            if ready_state(tab).await.as_deref() == Some("complete") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    // 2. Network: no request in flight for 500 ms (at most 5 s; long polling never ends).
    // Quiet counts from the action too, so a request that a timer starts just after it
    // is still waited for.
    let net_deadline = (Instant::now() + NETWORK_MAX).min(deadline);
    while running() && Instant::now() < net_deadline {
        let quiet = tab.watch.network_quiet_for().min(start.elapsed());
        if tab.watch.inflight() == 0 && quiet >= NETWORK_QUIET {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    if tab.watch.inflight() > 0 {
        tracing::debug!(urls = ?tab.watch.inflight_urls(), "the network was still busy at the end of the wait");
    }
    // 3. DOM: no mutation for 300 ms (at most 2.5 s).
    let left = deadline.saturating_duration_since(Instant::now());
    if running() && !left.is_zero() {
        let mut probe = EvaluateParams::new(crate::js::dom_stable(DOM_QUIET_MS, DOM_MAX_MS));
        probe.await_promise = Some(true);
        let _ = tokio::time::timeout(left, tab.page.evaluate_expression(probe)).await;
    }
}
