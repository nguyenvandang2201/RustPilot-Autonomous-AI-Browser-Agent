//! Politeness per site: at most a few agents load pages of one domain at a time, and loads
//! of one domain are spaced out.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// Domains remembered before idle ones are forgotten.
const MAX_DOMAINS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DomainLimits {
    /// Page loads of one domain in progress at once.
    pub concurrent: usize,
    /// Time between the starts of two page loads of one domain.
    pub min_interval: Duration,
}

impl Default for DomainLimits {
    fn default() -> Self {
        Self {
            concurrent: 2,
            min_interval: Duration::from_millis(500),
        }
    }
}

struct Domain {
    slots: Arc<Semaphore>,
    next_start: tokio::sync::Mutex<Instant>,
}

/// Shared by every agent of the process.
pub struct DomainLimiter {
    limits: DomainLimits,
    domains: Mutex<HashMap<String, Arc<Domain>>>,
}

/// Held while a page of the domain loads.
#[derive(Debug)]
pub struct DomainPermit {
    _slot: Option<OwnedSemaphorePermit>,
    /// How long the caller waited.
    pub waited: Duration,
}

impl DomainLimiter {
    #[must_use]
    pub fn new(limits: DomainLimits) -> Self {
        Self {
            limits,
            domains: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn limits(&self) -> DomainLimits {
        self.limits
    }

    fn domain(&self, name: &str) -> Arc<Domain> {
        let mut map = match self.domains.lock() {
            Ok(m) => m,
            Err(p) => p.into_inner(),
        };
        if map.len() >= MAX_DOMAINS {
            let concurrent = self.limits.concurrent;
            map.retain(|_, d| d.slots.available_permits() < concurrent);
        }
        Arc::clone(map.entry(name.to_ascii_lowercase()).or_insert_with(|| {
            Arc::new(Domain {
                slots: Arc::new(Semaphore::new(self.limits.concurrent.max(1))),
                next_start: tokio::sync::Mutex::new(Instant::now()),
            })
        }))
    }

    /// Waits for a slot of the domain and for its turn.
    pub async fn acquire(&self, domain: &str) -> DomainPermit {
        let started = Instant::now();
        let d = self.domain(domain);
        // The semaphore is never closed, so this is always a permit.
        let slot = Arc::clone(&d.slots).acquire_owned().await.ok();
        {
            let mut next = d.next_start.lock().await;
            let now = Instant::now();
            if *next > now {
                tokio::time::sleep_until(*next).await;
            }
            *next = Instant::now() + self.limits.min_interval;
        }
        DomainPermit {
            _slot: slot,
            waited: started.elapsed(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn loads_of_one_domain_are_spaced_and_bounded() {
        let l = Arc::new(DomainLimiter::new(DomainLimits {
            concurrent: 2,
            min_interval: Duration::from_millis(500),
        }));
        let t0 = Instant::now();
        let a = l.acquire("example.com").await;
        let b = l.acquire("EXAMPLE.com").await;
        assert_eq!(b.waited, Duration::from_millis(500));
        // A third waits for a slot.
        let l2 = Arc::clone(&l);
        let third = tokio::spawn(async move { l2.acquire("example.com").await.waited });
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!third.is_finished());
        drop(a);
        let waited = third.await.unwrap();
        assert!(waited >= Duration::from_secs(3), "{waited:?}");
        // Another domain is not held up.
        let other = l.acquire("example.org").await;
        assert_eq!(other.waited, Duration::ZERO);
        drop(b);
        assert!(t0.elapsed() >= Duration::from_secs(3));
    }
}
