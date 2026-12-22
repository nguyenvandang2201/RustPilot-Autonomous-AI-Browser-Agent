//! The request guard: every request of a tab (documents, redirects, scripts, images, XHR)
//! is paused with `Fetch.enable`, checked against the policy, and the host name resolved and
//! checked again, before Chrome may send it.
//!
//! A redirect is a new request, so it is checked too. Requests of frames from other sites
//! and of workers run in their own targets and are not seen here; the egress proxy covers
//! them (`network.proxy`).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chromey::Page;
use chromey::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EnableParams, EventRequestPaused, FailRequestParams, RequestPattern,
    RequestStage,
};
use chromey::cdp::browser_protocol::network::ErrorReason;
use futures::StreamExt as _;
use rp_core::{Decision, Policy};

use crate::error::BrowserError;

/// How long a resolved name is trusted.
const DNS_TTL: Duration = Duration::from_secs(60);
/// Notes about blocked requests kept for the next tool result.
const MAX_NOTES: usize = 20;

/// Resolves host names for the guard.
#[async_trait]
pub trait Resolver: Send + Sync {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, String>;
}

/// The operating system's resolver.
pub struct SystemResolver;

#[async_trait]
impl Resolver for SystemResolver {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        let addrs =
            tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host, 443)))
                .await
                .map_err(|_| format!("resolving {host} timed out"))?
                .map_err(|e| e.to_string())?;
        Ok(addrs.map(|a| a.ip()).collect())
    }
}

/// Fixed answers, for tests (names not listed fail to resolve).
#[derive(Debug, Default, Clone)]
pub struct StaticResolver(pub HashMap<String, Vec<IpAddr>>);

#[async_trait]
impl Resolver for StaticResolver {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        self.0
            .get(&host.to_ascii_lowercase())
            .cloned()
            .ok_or_else(|| format!("{host} is unknown"))
    }
}

/// The checks shared by every tab of a session.
pub(crate) struct FetchGuard {
    policy: Arc<dyn Policy>,
    resolver: Arc<dyn Resolver>,
    dns: bool,
    cache: Mutex<HashMap<String, (Instant, Vec<IpAddr>)>>,
    notes: Mutex<Vec<String>>,
    pub(crate) blocked: std::sync::atomic::AtomicU64,
}

impl FetchGuard {
    pub fn new(policy: Arc<dyn Policy>, resolver: Arc<dyn Resolver>, dns: bool) -> Self {
        Self {
            policy,
            resolver,
            dns,
            cache: Mutex::new(HashMap::new()),
            notes: Mutex::new(Vec::new()),
            blocked: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Notes about requests blocked since the last call.
    pub fn take_notes(&self) -> Vec<String> {
        self.notes
            .lock()
            .map(|mut n| std::mem::take(&mut *n))
            .unwrap_or_default()
    }

    fn note(&self, text: String) {
        self.blocked
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::info!("{text}");
        if let Ok(mut n) = self.notes.lock()
            && n.len() < MAX_NOTES
            && !n.contains(&text)
        {
            n.push(text);
        }
    }

    async fn resolve(&self, host: &str) -> Option<Vec<IpAddr>> {
        if let Ok(c) = self.cache.lock()
            && let Some((at, ips)) = c.get(host)
            && at.elapsed() < DNS_TTL
        {
            return Some(ips.clone());
        }
        match self.resolver.lookup(host).await {
            Ok(ips) => {
                if let Ok(mut c) = self.cache.lock() {
                    c.insert(host.to_owned(), (Instant::now(), ips.clone()));
                }
                Some(ips)
            }
            // Chrome will fail to resolve it too and report the error.
            Err(_) => None,
        }
    }

    /// Why a request must not be sent, or `None`.
    pub async fn check(&self, url: &str) -> Option<String> {
        if let Decision::Deny { reason } = self.policy.check_request(url) {
            return Some(reason);
        }
        if !self.dns {
            return None;
        }
        let parsed = url::Url::parse(url).ok()?;
        let url::Host::Domain(name) = parsed.host()? else {
            // IP literals were checked by `check_request`.
            return None;
        };
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        let ips = self.resolve(&name).await?;
        match self.policy.check_resolved(&name, &ips) {
            Decision::Deny { reason } => Some(reason),
            _ => None,
        }
    }

    /// Pauses every request of `page` for the checks. Returns the task that answers them.
    pub async fn install(
        self: &Arc<Self>,
        page: &Page,
    ) -> Result<tokio::task::JoinHandle<()>, BrowserError> {
        let mut events = page.event_listener::<EventRequestPaused>().await?;
        // chromey answers paused requests itself unless told that someone else does (the
        // flag is inverted: `false` hands them to us).
        page.set_request_interception(false).await?;
        page.execute(EnableParams {
            patterns: Some(vec![RequestPattern {
                url_pattern: Some("*".into()),
                resource_type: None,
                request_stage: Some(RequestStage::Request),
            }]),
            handle_auth_requests: None,
        })
        .await?;
        let guard = Arc::clone(self);
        let page = page.clone();
        Ok(tokio::spawn(async move {
            while let Some(ev) = events.next().await {
                let guard = Arc::clone(&guard);
                let page = page.clone();
                // One task per request: a slow DNS answer must not hold up the others.
                tokio::spawn(async move {
                    let url = ev.request.url.clone();
                    let id = ev.request_id.clone();
                    let verdict = guard.check(&url).await;
                    let sent = match verdict {
                        None => page
                            .execute(ContinueRequestParams::new(id))
                            .await
                            .map(|_| ()),
                        Some(reason) => {
                            let shown: String = url.chars().take(200).collect();
                            guard
                                .note(format!("RustPilot blocked a request to {shown}: {reason}."));
                            page.execute(FailRequestParams::new(id, ErrorReason::BlockedByClient))
                                .await
                                .map(|_| ())
                        }
                    };
                    if let Err(e) = sent {
                        tracing::debug!("answering a paused request: {e}");
                    }
                });
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rp_core::{ActionContext, Decision, Guards, Policy};

    use super::*;

    /// Allows everything but private addresses, like the default profile.
    struct Rules;

    impl Policy for Rules {
        fn check_url(&self, _url: &str) -> Decision {
            Decision::Allow
        }
        fn check_action(&self, _ctx: &ActionContext<'_>) -> Decision {
            Decision::Allow
        }
        fn check_request(&self, url: &str) -> Decision {
            if url.contains("169.254.") {
                Decision::Deny {
                    reason: "link-local".into(),
                }
            } else {
                Decision::Allow
            }
        }
        fn check_resolved(&self, host: &str, ips: &[IpAddr]) -> Decision {
            if ips.iter().any(|ip| ip.is_loopback()) {
                Decision::Deny {
                    reason: format!("{host} is loopback"),
                }
            } else {
                Decision::Allow
            }
        }
        fn guards(&self) -> Guards {
            Guards {
                requests: true,
                dns: true,
            }
        }
    }

    #[tokio::test]
    async fn names_are_resolved_and_checked() {
        let mut map = HashMap::new();
        map.insert("rebind.test".to_owned(), vec!["127.0.0.1".parse().unwrap()]);
        map.insert("ok.test".to_owned(), vec!["93.184.215.14".parse().unwrap()]);
        let g = FetchGuard::new(Arc::new(Rules), Arc::new(StaticResolver(map)), true);
        assert!(g.check("http://rebind.test/x").await.is_some());
        assert_eq!(g.check("https://ok.test/").await, None);
        assert!(g.check("http://169.254.169.254/").await.is_some());
        // Unknown names are left to Chrome, which fails to load them.
        assert_eq!(g.check("https://nowhere.test/").await, None);
        let no_dns = FetchGuard::new(Arc::new(Rules), Arc::new(StaticResolver::default()), false);
        assert_eq!(no_dns.check("http://rebind.test/x").await, None);
    }
}
