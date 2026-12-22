//! Downloads: reported to the model, kept in the quarantine folder, executables blocked and
//! large files stopped.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use chromey::cdp::browser_protocol::browser::{
    BrowserContextId, CancelDownloadParams, DownloadProgressState, EventDownloadProgress,
    EventDownloadWillBegin,
};
use chromey::listeners::EventStream;
use futures::StreamExt as _;
use rp_core::StateChange;
use tokio::sync::Mutex;

/// Limits on downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadLimits {
    /// Larger downloads are cancelled and deleted.
    pub max_bytes: u64,
    /// Refuse files that can run code (`.exe`, `.msi`, `.sh`, …).
    pub block_executables: bool,
}

impl Default for DownloadLimits {
    fn default() -> Self {
        Self {
            max_bytes: 100 * 1024 * 1024,
            block_executables: true,
        }
    }
}

/// Extensions of files that run code when opened.
const EXECUTABLE: &[&str] = &[
    "apk", "app", "appimage", "bat", "bin", "cmd", "com", "cpl", "deb", "dll", "dmg", "dylib",
    "exe", "hta", "jar", "js", "jse", "lnk", "msi", "msix", "msp", "pkg", "ps1", "psm1", "reg",
    "rpm", "run", "scr", "sh", "so", "vb", "vbe", "vbs", "ws", "wsf",
];

/// Whether a file name ends in an executable extension (case-insensitive, last extension).
#[must_use]
pub fn is_executable(name: &str) -> bool {
    let name = name
        .trim()
        .trim_end_matches(['.', ' '])
        .to_ascii_lowercase();
    match name.rsplit_once('.') {
        Some((_, ext)) => EXECUTABLE.contains(&ext),
        None => false,
    }
}

/// What the watcher reports to the session.
#[derive(Default)]
pub(crate) struct DownloadLog {
    /// `state_changes` for the next tool result.
    pub changes: Vec<StateChange>,
    /// Notes for the next tool result (blocked or stopped downloads).
    pub notes: Vec<String>,
}

pub(crate) enum DownloadEvent {
    Begin(Arc<EventDownloadWillBegin>),
    Progress(Arc<EventDownloadProgress>),
}

pub(crate) struct Watcher {
    pub browser: Arc<Mutex<chromey::Browser>>,
    pub context: BrowserContextId,
    pub dir: PathBuf,
    pub limits: DownloadLimits,
    /// Target ids of the session's tabs: downloads from other sessions are ignored.
    pub frames: Arc<std::sync::Mutex<HashSet<String>>>,
    pub log: Arc<std::sync::Mutex<DownloadLog>>,
}

fn mb(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

impl Watcher {
    async fn cancel(&self, guid: &str) {
        let params = CancelDownloadParams {
            guid: guid.to_owned(),
            browser_context_id: Some(self.context.clone()),
        };
        let b = self.browser.lock().await;
        if let Err(e) = b.execute(params).await {
            tracing::debug!("cancelling download {guid}: {e}");
        }
        drop(b);
        // Downloads are saved under their guid (AllowAndName).
        let _ = tokio::fs::remove_file(self.dir.join(guid)).await;
    }

    fn note(&self, text: String) {
        if let Ok(mut l) = self.log.lock() {
            l.notes.push(text);
        }
    }

    pub async fn run(
        self,
        begin: EventStream<EventDownloadWillBegin>,
        progress: EventStream<EventDownloadProgress>,
    ) {
        let mut events = futures::stream::select(
            begin.map(DownloadEvent::Begin),
            progress.map(DownloadEvent::Progress),
        );
        let mut ours: HashSet<String> = HashSet::new();
        while let Some(ev) = events.next().await {
            match ev {
                DownloadEvent::Begin(ev) => {
                    let mine = self
                        .frames
                        .lock()
                        .is_ok_and(|f| f.contains(ev.frame_id.inner()));
                    if !mine {
                        continue;
                    }
                    let name = crate::session::clean(&ev.suggested_filename);
                    if self.limits.block_executables && is_executable(&name) {
                        self.cancel(&ev.guid).await;
                        self.note(format!(
                            "The download of \"{name}\" was blocked: RustPilot does not download files that can run programs."
                        ));
                        continue;
                    }
                    ours.insert(ev.guid.clone());
                    if let Ok(mut l) = self.log.lock() {
                        l.changes.push(StateChange::DownloadStarted {
                            download_id: ev.guid.clone(),
                            url: crate::session::clean(&ev.url),
                        });
                    }
                }
                DownloadEvent::Progress(ev) => {
                    if !ours.contains(&ev.guid) {
                        continue;
                    }
                    let max = self.limits.max_bytes as f64;
                    if ev.received_bytes > max || ev.total_bytes > max {
                        ours.remove(&ev.guid);
                        self.cancel(&ev.guid).await;
                        self.note(format!(
                            "A download was stopped and deleted: it is larger than the {} MB limit.",
                            mb(self.limits.max_bytes)
                        ));
                    } else if matches!(
                        ev.state,
                        DownloadProgressState::Completed | DownloadProgressState::Canceled
                    ) {
                        ours.remove(&ev.guid);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executables_are_recognized() {
        for name in [
            "setup.exe",
            "SETUP.EXE",
            "invoice.pdf.exe",
            "run.sh",
            "app.msi",
            "x.ps1",
            "trick.exe.",
            "a.JAR",
        ] {
            assert!(is_executable(name), "{name}");
        }
        for name in [
            "report.pdf",
            "data.csv",
            "photo.jpeg",
            "archive.zip",
            "README",
            "exe",
            "notes.txt",
        ] {
            assert!(!is_executable(name), "{name}");
        }
    }
}
