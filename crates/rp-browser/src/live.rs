//! The live view: a screencast of the active tab and the box of the element being acted on.

use std::sync::Arc;

use base64::Engine as _;
use chromey::Page;
use chromey::cdp::browser_protocol::page::{
    EventScreencastFrame, ScreencastFrameAckParams, StartScreencastFormat, StartScreencastParams,
    StopScreencastParams,
};
use futures::StreamExt as _;
use tokio::sync::watch;

use crate::error::BrowserError;

/// One picture of the active tab.
#[derive(Debug, Clone)]
pub struct LiveFrame {
    pub jpeg: Arc<Vec<u8>>,
    /// Counts frames, so a consumer can tell a new picture from the one it has.
    pub number: u64,
}

/// The element an action is about to touch, in CSS pixels of the viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub viewport_width: f64,
    pub viewport_height: f64,
}

/// What a viewer receives: the latest picture and the latest mark (`None`: nothing marked).
#[derive(Debug, Clone)]
pub struct LiveView {
    pub frames: watch::Receiver<Option<LiveFrame>>,
    pub marks: watch::Receiver<Option<Mark>>,
}

/// The sending side, kept by the session.
pub(crate) struct Live {
    frames: watch::Sender<Option<LiveFrame>>,
    pub marks: watch::Sender<Option<Mark>>,
    /// The tab being cast and the task that forwards its frames.
    cast: Option<(String, Page, tokio::task::JoinHandle<()>)>,
}

impl Live {
    pub fn new() -> Self {
        Self {
            frames: watch::Sender::new(None),
            marks: watch::Sender::new(None),
            cast: None,
        }
    }

    pub fn view(&self) -> LiveView {
        LiveView {
            frames: self.frames.subscribe(),
            marks: self.marks.subscribe(),
        }
    }

    /// Casts `page` (the active tab) unless it is already being cast.
    pub async fn follow(&mut self, target_id: &str, page: &Page) -> Result<(), BrowserError> {
        if self.cast.as_ref().is_some_and(|(t, _, _)| t == target_id) {
            return Ok(());
        }
        self.stop().await;
        let mut events = page.event_listener::<EventScreencastFrame>().await?;
        page.execute(StartScreencastParams {
            format: Some(StartScreencastFormat::Jpeg),
            quality: Some(60),
            max_width: Some(1280),
            max_height: Some(800),
            every_nth_frame: Some(1),
        })
        .await?;
        let sender = self.frames.clone();
        let p = page.clone();
        let task = tokio::spawn(async move {
            let mut number = sender.borrow().as_ref().map_or(0, |f| f.number);
            while let Some(ev) = events.next().await {
                // Chrome sends the next frame only after this one is acknowledged.
                let _ = p
                    .execute(ScreencastFrameAckParams::new(ev.session_id))
                    .await;
                let data: &str = ev.data.as_ref();
                let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(data) else {
                    continue;
                };
                number += 1;
                sender.send_replace(Some(LiveFrame {
                    jpeg: Arc::new(jpeg),
                    number,
                }));
            }
        });
        self.cast = Some((target_id.to_owned(), page.clone(), task));
        Ok(())
    }

    pub async fn stop(&mut self) {
        if let Some((_, page, task)) = self.cast.take() {
            task.abort();
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                page.execute(StopScreencastParams::default()),
            )
            .await;
        }
    }

    pub fn mark(&self, mark: Option<Mark>) {
        self.marks.send_if_modified(|m| {
            let changed = *m != mark;
            *m = mark;
            changed
        });
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some((_, _, task)) = self.cast.take() {
            task.abort();
        }
    }
}
