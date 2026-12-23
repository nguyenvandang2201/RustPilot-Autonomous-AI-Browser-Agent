//! A pool of Chrome processes, each serving several sessions.
//!
//! - `browsers` Chrome processes are started up front, so a lease only has to open a
//!   `BrowserContext` (tens of milliseconds) instead of starting Chrome (a second or more).
//! - Every lease is a fresh context, disposed of when the lease ends: cookies, storage and
//!   cache never carry over from one task to the next.
//! - A lease goes to the healthy process with the fewest sessions; a process that died is
//!   started again.
//! - A process whose memory grew past `max_memory_mb` takes no new sessions and is restarted
//!   once its last session ends.
//! - Leases are RAII: dropping one closes its session in the background. `release` closes it
//!   in place and should be preferred.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use crate::error::BrowserError;
use crate::launch::{Browser, ChromeConfig};
use crate::session::{Session, SessionOptions};

#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub chrome: ChromeConfig,
    /// Chrome processes.
    pub browsers: usize,
    /// Sessions per process.
    pub contexts_per_browser: usize,
    /// Restart a process (once idle) when its memory passes this, in MB.
    pub max_memory_mb: Option<u64>,
    /// How long a lease waits for a free session before it fails.
    pub lease_timeout: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            chrome: ChromeConfig::default(),
            browsers: 1,
            contexts_per_browser: 4,
            max_memory_mb: Some(2048),
            lease_timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    pub browsers: usize,
    pub capacity: usize,
    /// Sessions leased now.
    pub open_contexts: usize,
    /// Processes started again after a crash or for memory.
    pub restarts: u64,
}

struct Member {
    browser: Option<Browser>,
    leases: usize,
    /// Takes no new sessions; restarted when the last one ends.
    retiring: bool,
}

struct Inner {
    config: PoolConfig,
    slots: Arc<Semaphore>,
    members: Mutex<Vec<Member>>,
    open: AtomicUsize,
    restarts: AtomicU64,
}

/// Cheap to clone.
#[derive(Clone)]
pub struct BrowserPool {
    inner: Arc<Inner>,
}

/// A session from the pool.
pub struct Lease {
    session: Option<Session>,
    inner: Arc<Inner>,
    member: usize,
    /// Held until the context is closed, so the pool never has more open than its capacity.
    slot: Option<OwnedSemaphorePermit>,
}

impl BrowserPool {
    /// Starts every Chrome process of the pool.
    pub async fn start(config: PoolConfig) -> Result<Self, BrowserError> {
        let n = config.browsers.max(1);
        let launches = (0..n).map(|_| Browser::launch(&config.chrome));
        let mut members = Vec::with_capacity(n);
        for b in futures::future::join_all(launches).await {
            members.push(Member {
                browser: Some(b?),
                leases: 0,
                retiring: false,
            });
        }
        let capacity = n * config.contexts_per_browser.max(1);
        Ok(Self {
            inner: Arc::new(Inner {
                slots: Arc::new(Semaphore::new(capacity)),
                members: Mutex::new(members),
                open: AtomicUsize::new(0),
                restarts: AtomicU64::new(0),
                config,
            }),
        })
    }

    /// A fresh session. Waits up to `lease_timeout` for a free one.
    pub async fn lease(&self, opts: SessionOptions) -> Result<Lease, BrowserError> {
        let slot = tokio::time::timeout(
            self.inner.config.lease_timeout,
            Arc::clone(&self.inner.slots).acquire_owned(),
        )
        .await
        .map_err(|_| {
            BrowserError::Launch(format!(
                "no browser session became free within {} s",
                self.inner.config.lease_timeout.as_secs()
            ))
        })?
        .map_err(|_| BrowserError::Launch("the browser pool is shut down".into()))?;

        let mut members = self.inner.members.lock().await;
        // The healthy, non-retiring process with the fewest sessions.
        let mut order: Vec<usize> = (0..members.len()).collect();
        order.sort_by_key(|&i| (members[i].retiring, members[i].leases));
        let mut chosen = None;
        for i in order {
            if members[i].retiring {
                continue;
            }
            let alive = match &members[i].browser {
                Some(b) => b.is_alive().await,
                None => false,
            };
            if !alive {
                // Only replace a dead process nobody is using any more; its sessions fail
                // on their own.
                if members[i].leases > 0 {
                    continue;
                }
                if let Some(dead) = members[i].browser.take() {
                    dead.shutdown().await;
                }
                members[i].browser = Some(Browser::launch(&self.inner.config.chrome).await?);
                self.inner.restarts.fetch_add(1, Ordering::Relaxed);
            }
            chosen = Some(i);
            break;
        }
        let Some(i) = chosen else {
            return Err(BrowserError::Launch(
                "every browser of the pool is crashed or being restarted".into(),
            ));
        };
        members[i].leases += 1;
        let opened = match &members[i].browser {
            Some(b) => b.new_session(opts).await,
            None => Err(BrowserError::Launch("the browser is gone".into())),
        };
        match opened {
            Ok(session) => {
                self.inner.open.fetch_add(1, Ordering::SeqCst);
                Ok(Lease {
                    session: Some(session),
                    inner: Arc::clone(&self.inner),
                    member: i,
                    slot: Some(slot),
                })
            }
            Err(e) => {
                members[i].leases -= 1;
                Err(e)
            }
        }
    }

    #[must_use]
    pub fn stats(&self) -> PoolStats {
        let capacity =
            self.inner.config.browsers.max(1) * self.inner.config.contexts_per_browser.max(1);
        PoolStats {
            browsers: self.inner.config.browsers.max(1),
            capacity,
            open_contexts: self.inner.open.load(Ordering::SeqCst),
            restarts: self.inner.restarts.load(Ordering::Relaxed),
        }
    }

    /// Memory of each Chrome process with its helpers, in MB (Linux only).
    pub async fn memory_mb(&self) -> Vec<Option<u64>> {
        let members = self.inner.members.lock().await;
        let mut out = Vec::new();
        for m in members.iter() {
            out.push(match &m.browser {
                Some(b) => b.memory_mb().await,
                None => None,
            });
        }
        out
    }

    /// Stops every process. Leases still out fail from then on.
    pub async fn shutdown(&self) {
        self.inner.slots.close();
        let mut members = self.inner.members.lock().await;
        for m in members.iter_mut() {
            if let Some(b) = m.browser.take() {
                b.shutdown().await;
            }
        }
    }
}

impl Inner {
    async fn give_back(&self, member: usize) {
        self.open.fetch_sub(1, Ordering::SeqCst);
        let mut members = self.members.lock().await;
        let Some(m) = members.get_mut(member) else {
            return;
        };
        m.leases = m.leases.saturating_sub(1);
        if !m.retiring
            && let (Some(max), Some(b)) = (self.config.max_memory_mb, &m.browser)
            && b.memory_mb().await.is_some_and(|mb| mb > max)
        {
            tracing::info!("a pooled Chrome passed {max} MB; restarting it once idle");
            m.retiring = true;
        }
        if m.retiring && m.leases == 0 {
            if let Some(old) = m.browser.take() {
                old.shutdown().await;
            }
            match Browser::launch(&self.config.chrome).await {
                Ok(b) => {
                    m.browser = Some(b);
                    m.retiring = false;
                    self.restarts.fetch_add(1, Ordering::Relaxed);
                }
                // Left empty: the next lease starts it, or reports why it cannot.
                Err(e) => {
                    tracing::warn!("restarting a pooled Chrome failed: {e}");
                    m.retiring = false;
                }
            }
        }
    }
}

impl Lease {
    /// Closes the session (its context and everything in it) and frees the slot.
    pub async fn release(mut self) {
        if let Some(s) = self.session.take() {
            s.close().await;
            self.inner.give_back(self.member).await;
        }
        drop(self.slot.take());
    }

    /// Asks the pool to restart this session's Chrome once it is idle.
    pub async fn retire_browser(&self) {
        if let Some(m) = self.inner.members.lock().await.get_mut(self.member) {
            m.retiring = true;
        }
    }
}

impl Deref for Lease {
    type Target = Session;

    #[allow(clippy::expect_used)]
    fn deref(&self) -> &Session {
        // Only `release` and `drop` take the session, and both consume the lease.
        self.session
            .as_ref()
            .expect("a lease has its session until it ends")
    }
}

impl DerefMut for Lease {
    #[allow(clippy::expect_used)]
    fn deref_mut(&mut self) -> &mut Session {
        self.session
            .as_mut()
            .expect("a lease has its session until it ends")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(s) = self.session.take() {
            let inner = Arc::clone(&self.inner);
            let member = self.member;
            // The slot moves into the task: it stays taken until the context is gone.
            let slot = self.slot.take();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    s.close().await;
                    inner.give_back(member).await;
                    drop(slot);
                });
            } else {
                inner.open.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}
