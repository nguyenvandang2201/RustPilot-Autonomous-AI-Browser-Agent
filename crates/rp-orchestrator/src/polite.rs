//! Politeness for research: robots.txt and a rate limit per domain on every navigation an
//! agent asks for.
//!
//! [`PoliteExecutor`] wraps the browser of an agent. Before a batch runs, each `navigate`
//! in it is checked against the robots.txt of its site (fetched once per origin and cached),
//! and the batch holds a [`DomainLimiter`] permit for each site it navigates to. A navigation
//! that robots.txt forbids fails like any failed action: the calls after it are not run.
//!
//! Links the agent clicks are not checked (the browser follows them itself); research
//! agents reach new sites by `navigate`, which is.

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rp_agent::Executor;
use rp_browser::BatchReport;
use rp_core::outcome::HALT_TEXT;
use rp_core::{ToolCall, ToolOutcome};
use rp_research::Robots;
use url::Url;

use crate::scheduler::{DomainLimiter, DomainPermit};

/// The product token RustPilot matches robots.txt groups with.
pub const ROBOTS_AGENT: &str = "RustPilot";

/// Where robots.txt files come from.
#[async_trait]
pub trait RobotsSource: Send + Sync {
    /// The rules for `origin` (`scheme://host[:port]`).
    async fn robots(&self, origin: &str) -> Arc<Robots>;
}

/// robots.txt over HTTP, cached per origin.
pub struct HttpRobots {
    client: reqwest::Client,
    cache: Mutex<HashMap<String, (Instant, Arc<Robots>)>>,
    ttl: Duration,
}

impl HttpRobots {
    /// `hosts` maps host names to addresses without DNS (test sites behind
    /// `--host-resolver-rules`).
    pub fn new(hosts: &[(String, SocketAddr)]) -> Result<Self, reqwest::Error> {
        let mut b = reqwest::Client::builder()
            .user_agent(concat!(
                "RustPilot/",
                env!("CARGO_PKG_VERSION"),
                " (robots.txt)"
            ))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(5));
        for (host, addr) in hosts {
            b = b.resolve(host, *addr);
        }
        Ok(Self {
            client: b.build()?,
            cache: Mutex::new(HashMap::new()),
            ttl: Duration::from_secs(24 * 3600),
        })
    }

    async fn fetch(&self, origin: &str) -> (Robots, Duration) {
        let url = format!("{origin}/robots.txt");
        match self.client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.text().await {
                Ok(text) => (Robots::parse(&text), self.ttl),
                Err(_) => (Robots::disallow_all(), Duration::from_secs(300)),
            },
            // RFC 9309: 4xx means no rules; 5xx and network errors mean "assume disallow".
            Ok(resp) if resp.status().is_client_error() => (Robots::allow_all(), self.ttl),
            Ok(_) | Err(_) => (Robots::disallow_all(), Duration::from_secs(300)),
        }
    }
}

#[async_trait]
impl RobotsSource for HttpRobots {
    async fn robots(&self, origin: &str) -> Arc<Robots> {
        if let Ok(cache) = self.cache.lock()
            && let Some((until, r)) = cache.get(origin)
            && *until > Instant::now()
        {
            return Arc::clone(r);
        }
        let (robots, ttl) = self.fetch(origin).await;
        let robots = Arc::new(robots);
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() > 10_000 {
                cache.clear();
            }
            cache.insert(
                origin.to_owned(),
                (Instant::now() + ttl, Arc::clone(&robots)),
            );
        }
        robots
    }
}

/// Fixed rules per origin (tests, or sites configured by hand); other origins allow all.
#[derive(Default)]
pub struct StaticRobots(pub HashMap<String, Arc<Robots>>);

#[async_trait]
impl RobotsSource for StaticRobots {
    async fn robots(&self, origin: &str) -> Arc<Robots> {
        self.0
            .get(origin)
            .cloned()
            .unwrap_or_else(|| Arc::new(Robots::allow_all()))
    }
}

/// What every polite browser of the process shares.
pub struct Politeness {
    pub robots: Option<Arc<dyn RobotsSource>>,
    pub limiter: Arc<DomainLimiter>,
}

/// The web page a `navigate` call goes to, if it names one.
fn target(call: &ToolCall) -> Option<Url> {
    if call.name != "navigate" {
        return None;
    }
    let raw = call.input["url"].as_str()?.trim();
    let url = Url::parse(raw).ok().or_else(|| {
        raw.contains('.')
            .then(|| Url::parse(&format!("https://{raw}")).ok())?
    })?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// An agent's browser that asks robots.txt and the domain limiter before navigating.
pub struct PoliteExecutor<E> {
    inner: E,
    polite: Arc<Politeness>,
    /// Navigations refused so far.
    pub refused: u32,
}

impl<E: Executor> PoliteExecutor<E> {
    pub fn new(inner: E, polite: Arc<Politeness>) -> Self {
        Self {
            inner,
            polite,
            refused: 0,
        }
    }

    pub fn into_inner(self) -> E {
        self.inner
    }

    /// The first call robots.txt forbids, with the reason.
    async fn first_refused(&self, calls: &[ToolCall]) -> Option<(usize, String)> {
        let robots = self.polite.robots.as_ref()?;
        for (i, call) in calls.iter().enumerate() {
            let Some(url) = target(call) else { continue };
            let rules = robots.robots(&origin(&url)).await;
            let path = match url.query() {
                Some(q) => format!("{}?{q}", url.path()),
                None => url.path().to_owned(),
            };
            if !rules.allows(ROBOTS_AGENT, &path) {
                return Some((
                    i,
                    format!(
                        "Not opened: the robots.txt of {} does not allow automated visits to {}. \
                         Use another source.",
                        url.host_str().unwrap_or(""),
                        url.path()
                    ),
                ));
            }
        }
        None
    }
}

#[async_trait]
impl<E: Executor> Executor for PoliteExecutor<E> {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let refused = self.first_refused(calls).await;
        let end = refused.as_ref().map_or(calls.len(), |(i, _)| *i);
        let allowed = &calls[..end];

        // One permit per site, taken in a fixed order so two batches cannot wait on each other.
        let domains: BTreeSet<String> = allowed
            .iter()
            .filter_map(target)
            .filter_map(|u| u.host_str().map(str::to_owned))
            .collect();
        let mut permits: Vec<DomainPermit> = Vec::with_capacity(domains.len());
        for d in &domains {
            permits.push(self.polite.limiter.acquire(d).await);
        }
        let mut report = if allowed.is_empty() {
            BatchReport::default()
        } else {
            self.inner.run_batch(allowed).await
        };
        drop(permits);

        if let Some((i, why)) = refused {
            self.refused += 1;
            let halted = report.outcomes.iter().any(|o| o.is_error) || report.crashed.is_some();
            for (j, call) in calls.iter().enumerate().skip(i) {
                let text = if j == i && !halted {
                    why.as_str()
                } else {
                    HALT_TEXT
                };
                report.outcomes.push(ToolOutcome::error(call, text));
            }
        }
        report
    }

    async fn page(&self) -> Option<(String, String)> {
        self.inner.page().await
    }

    async fn screenshot(&self) -> Option<Vec<u8>> {
        self.inner.screenshot().await
    }

    async fn fingerprint(&self) -> Option<u64> {
        self.inner.fingerprint().await
    }

    async fn after_takeover(&mut self) {
        self.inner.after_takeover().await;
    }

    async fn visited(&self) -> Vec<String> {
        self.inner.visited().await
    }

    async fn source_page(&self) -> Option<(String, String)> {
        self.inner.source_page().await
    }

    async fn export_state(&self) -> Option<serde_json::Value> {
        self.inner.export_state().await
    }

    async fn restore_state(&mut self, state: &serde_json::Value) -> Result<(), String> {
        self.inner.restore_state(state).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::DomainLimits;
    use serde_json::json;

    #[derive(Default)]
    struct Log(Vec<String>);

    #[async_trait]
    impl Executor for Log {
        async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
            self.0.extend(calls.iter().map(|c| c.name.clone()));
            BatchReport {
                outcomes: calls.iter().map(|c| ToolOutcome::text(c, "ok")).collect(),
                ..BatchReport::default()
            }
        }
        async fn page(&self) -> Option<(String, String)> {
            None
        }
        async fn screenshot(&self) -> Option<Vec<u8>> {
            None
        }
        async fn fingerprint(&self) -> Option<u64> {
            None
        }
    }

    fn call(name: &str, input: serde_json::Value) -> ToolCall {
        ToolCall {
            id: format!("c_{name}"),
            name: name.into(),
            input,
            toolset: Some("browser".into()),
        }
    }

    #[tokio::test]
    async fn refused_navigation_halts_the_rest_of_the_batch() {
        let mut rules = HashMap::new();
        rules.insert(
            "https://news.test".to_owned(),
            Arc::new(Robots::parse("User-agent: *\nDisallow: /private\n")),
        );
        let polite = Arc::new(Politeness {
            robots: Some(Arc::new(StaticRobots(rules))),
            limiter: Arc::new(DomainLimiter::new(DomainLimits::default())),
        });
        let mut exec = PoliteExecutor::new(Log::default(), polite);
        let calls = vec![
            call("navigate", json!({"url": "https://news.test/a"})),
            call("navigate", json!({"url": "news.test/private/b?x=1"})),
            call("get_page_text", json!({})),
        ];
        let report = exec.run_batch(&calls).await;
        assert_eq!(
            exec.inner.0,
            vec!["navigate"],
            "only the allowed prefix ran"
        );
        assert_eq!(report.outcomes.len(), 3);
        assert!(report.outcomes[1].is_error);
        assert!(
            report.outcomes[1]
                .joined_text()
                .contains("robots.txt of news.test")
        );
        assert_eq!(report.outcomes[2].joined_text(), HALT_TEXT);
        assert_eq!(exec.refused, 1);

        let ok = exec
            .run_batch(&[call(
                "navigate",
                json!({"url": "https://other.test/private"}),
            )])
            .await;
        assert!(!ok.outcomes[0].is_error);
    }

    #[test]
    fn finds_navigation_targets() {
        assert_eq!(
            target(&call("navigate", json!({"url": "example.com/x"}))).map(|u| u.to_string()),
            Some("https://example.com/x".into())
        );
        assert!(target(&call("navigate", json!({"url": "back"}))).is_none());
        assert!(target(&call("navigate", json!({"url": "file:///etc/passwd"}))).is_none());
        assert!(target(&call("left_click", json!({"url": "https://a.test"}))).is_none());
    }
}
