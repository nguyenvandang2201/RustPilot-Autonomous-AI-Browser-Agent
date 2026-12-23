//! Finding and launching Chrome.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chromey::BrowserConfig;
use chromey::error::CdpError;
use futures::StreamExt as _;
use tokio::sync::Mutex;

use crate::error::BrowserError;
use crate::session::{Session, SessionOptions};

const WATCH_INTERVAL: Duration = Duration::from_millis(200);

/// How to start Chrome.
#[derive(Debug, Clone)]
pub struct ChromeConfig {
    /// Chrome or Chromium binary; [`find_chrome`] when `None`.
    pub executable: Option<PathBuf>,
    pub headful: bool,
    /// Needed when running as root (containers, WSL) and on CI runners.
    pub no_sandbox: bool,
    /// Fixed viewport in CSS pixels; screenshots have exactly this size.
    pub viewport: (u32, u32),
    /// More command-line switches, such as the egress proxy of the policy
    /// (`rp_policy::egress::chrome_args`).
    pub extra_args: Vec<String>,
}

impl Default for ChromeConfig {
    fn default() -> Self {
        Self {
            executable: None,
            headful: false,
            no_sandbox: false,
            viewport: (1280, 800),
            extra_args: Vec::new(),
        }
    }
}

/// `RP_CHROME_PATH`, then the usual install locations for this OS.
#[must_use]
pub fn find_chrome() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RP_CHROME_PATH")
        && !p.trim().is_empty()
    {
        let path = PathBuf::from(p);
        return path.exists().then_some(path);
    }
    chrome_candidates().into_iter().find(|p| p.exists())
}

/// The usual install locations of Chrome (and Chromium-based browsers) on this OS, most
/// specific first.
#[must_use]
pub fn chrome_candidates() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "windows") {
        for p in [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ] {
            v.push(PathBuf::from(p));
        }
        // A per-user install.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            v.push(PathBuf::from(local).join(r"Google\Chrome\Application\chrome.exe"));
        }
        for p in [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ] {
            v.push(PathBuf::from(p));
        }
    } else if cfg!(target_os = "macos") {
        for p in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ] {
            v.push(PathBuf::from(p));
        }
    } else {
        for p in [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/opt/google/chrome/chrome",
        ] {
            v.push(PathBuf::from(p));
        }
    }
    v
}

/// A running Chrome with its own throwaway profile.
pub struct Browser {
    pub(crate) inner: Arc<Mutex<chromey::Browser>>,
    pub(crate) alive: Arc<AtomicBool>,
    pub(crate) viewport: (u32, u32),
    watchdog: tokio::task::JoinHandle<()>,
    profile: PathBuf,
    pid: Option<u32>,
}

fn fresh_profile_dir() -> Result<PathBuf, BrowserError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir =
        std::env::temp_dir().join(format!("rustpilot-profile-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|e| BrowserError::Launch(format!("creating the profile folder: {e}")))?;
    Ok(dir)
}

/// Deletes a profile folder. After a crash Chrome's helper processes live a moment longer and
/// still write to it, so the folder has to stay away for a while before this gives up trying.
async fn delete_profile(dir: &Path) {
    let mut last_error = None;
    let mut absent = 0;
    for _ in 0..50 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => absent = 0,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                absent += 1;
                if absent == 3 {
                    return;
                }
            }
            Err(e) => {
                absent = 0;
                last_error = Some(e);
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if dir.exists() {
        tracing::warn!(
            "could not delete the profile {}: {last_error:?}",
            dir.display()
        );
    }
}

/// Aborts the task it holds when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Stops the CDP handler as soon as the Chrome process is gone.
///
/// chromey's handler never finishes when the connection closes cleanly, and then every command
/// in flight would wait forever. Dropping the handler makes them all fail at once.
async fn watch(
    browser: Arc<Mutex<chromey::Browser>>,
    alive: Arc<AtomicBool>,
    handler: tokio::task::JoinHandle<()>,
) {
    let _handler = AbortOnDrop(handler);
    loop {
        tokio::time::sleep(WATCH_INTERVAL).await;
        if let Ok(Some(status)) = browser.lock().await.try_wait() {
            tracing::debug!("Chrome exited: {status}");
            alive.store(false, Ordering::SeqCst);
            return;
        }
    }
}

impl Browser {
    /// Launches Chrome. Each launch gets a fresh profile folder, deleted by [`shutdown`](Self::shutdown).
    pub async fn launch(cfg: &ChromeConfig) -> Result<Self, BrowserError> {
        let exe = match &cfg.executable {
            Some(p) => p.clone(),
            None => find_chrome().ok_or_else(|| {
                BrowserError::NotFound(
                    "install Chrome for Testing or set RP_CHROME_PATH".to_owned(),
                )
            })?,
        };
        if !Path::new(&exe).exists() {
            return Err(BrowserError::NotFound(exe.display().to_string()));
        }
        let profile = fresh_profile_dir()?;
        let mut builder = BrowserConfig::builder()
            .chrome_executable(&exe)
            .user_data_dir(&profile)
            .window_size(cfg.viewport.0, cfg.viewport.1)
            .launch_timeout(Duration::from_secs(30))
            .request_timeout(Duration::from_secs(30))
            .viewport(None);
        if cfg.no_sandbox {
            builder = builder.no_sandbox();
        }
        if cfg.headful {
            builder = builder.with_head();
        }
        if !cfg.extra_args.is_empty() {
            builder = builder.args(cfg.extra_args.iter().map(String::as_str));
        }
        let config = builder.build().map_err(BrowserError::Launch)?;
        let (mut browser, mut handler) = chromey::Browser::launch(config)
            .await
            .map_err(|e| BrowserError::Launch(e.to_string()))?;
        let pid = browser.get_mut_child().and_then(|c| c.as_mut_inner().id());
        let alive = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&alive);
        let handler = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                // Errors about single messages are harmless; a broken connection is final.
                if matches!(event, Err(CdpError::Ws(_))) {
                    break;
                }
            }
            flag.store(false, Ordering::SeqCst);
        });
        let inner = Arc::new(Mutex::new(browser));
        let watchdog = tokio::spawn(watch(Arc::clone(&inner), Arc::clone(&alive), handler));
        Ok(Self {
            inner,
            alive,
            viewport: cfg.viewport,
            watchdog,
            profile,
            pid,
        })
    }

    /// The Chrome process id.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Memory of Chrome and its helper processes in MB: the sum of their proportional set
    /// sizes, so pages shared between them count once. Linux only.
    pub async fn memory_mb(&self) -> Option<u64> {
        let pid = self.pid?;
        tokio::task::spawn_blocking(move || crate::procmem::tree_pss_kb(pid))
            .await
            .ok()
            .flatten()
            .map(|kb| kb / 1024)
    }

    /// Opens an isolated session (a new `BrowserContext` with one blank tab).
    pub async fn new_session(&self, opts: SessionOptions) -> Result<Session, BrowserError> {
        Session::open(
            Arc::clone(&self.inner),
            Arc::clone(&self.alive),
            self.viewport,
            opts,
        )
        .await
    }

    /// The throwaway profile folder of this launch.
    #[must_use]
    pub fn profile_dir(&self) -> &Path {
        &self.profile
    }

    /// Whether the Chrome process is still running and connected.
    pub async fn is_alive(&self) -> bool {
        crate::session::browser_alive(&self.inner, &self.alive).await
    }

    /// Kills Chrome without closing it cleanly (used to test crash handling).
    pub async fn kill(&self) {
        let mut b = self.inner.lock().await;
        let _ = b.kill().await;
    }

    /// Closes Chrome, waits for it to exit and deletes the profile folder.
    pub async fn shutdown(self) {
        {
            let mut b = self.inner.lock().await;
            let _ = tokio::time::timeout(Duration::from_secs(5), b.close()).await;
            if tokio::time::timeout(Duration::from_secs(10), b.wait())
                .await
                .is_err()
            {
                let _ = b.kill().await;
            }
        }
        self.watchdog.abort();
        delete_profile(&self.profile).await;
    }
}
