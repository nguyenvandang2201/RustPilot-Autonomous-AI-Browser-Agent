//! Takeover: the user drives the active tab through the live view (CAPTCHA, login, 2FA)
//! while the agent waits. Events arrive as [`UserInput`] and are sent with `Input.dispatch*`.

use std::sync::Arc;

use chromey::Page;
use chromey::cdp::browser_protocol::input::{
    DispatchKeyEventParams, DispatchKeyEventType, DispatchMouseEventParams, DispatchMouseEventType,
    InsertTextParams, MouseButton,
};
use rp_core::{PointerButton, UserInput};
use tokio::sync::watch;

use crate::input;

/// Sends the user's input to whichever tab is active. Cheap to clone.
#[derive(Clone)]
pub struct TakeoverHandle {
    pub(crate) page: watch::Receiver<Option<Page>>,
    pub(crate) viewport: (u32, u32),
    pub(crate) events: Arc<std::sync::atomic::AtomicU64>,
}

fn button(b: PointerButton) -> MouseButton {
    match b {
        PointerButton::Left => MouseButton::Left,
        PointerButton::Middle => MouseButton::Middle,
        PointerButton::Right => MouseButton::Right,
    }
}

impl TakeoverHandle {
    /// How many events were sent so far.
    #[must_use]
    pub fn sent(&self) -> u64 {
        self.events.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x.clamp(0.0, 1.0) * f64::from(self.viewport.0),
            y.clamp(0.0, 1.0) * f64::from(self.viewport.1),
        )
    }

    /// Sends one event to the active tab.
    pub async fn send(&self, event: &UserInput) -> Result<(), String> {
        if !event.is_valid() {
            return Err("invalid input event".into());
        }
        let page = self.page.borrow().clone().ok_or("no tab is open")?;
        let r = match event {
            UserInput::MouseMove { x, y, modifiers } => {
                let (px, py) = self.point(*x, *y);
                let mut p =
                    DispatchMouseEventParams::new(DispatchMouseEventType::MouseMoved, px, py);
                p.modifiers = Some(i64::from(*modifiers));
                page.execute(p).await.map(|_| ())
            }
            UserInput::MouseDown {
                x,
                y,
                button: b,
                click_count,
                modifiers,
            }
            | UserInput::MouseUp {
                x,
                y,
                button: b,
                click_count,
                modifiers,
            } => {
                let kind = if matches!(event, UserInput::MouseDown { .. }) {
                    DispatchMouseEventType::MousePressed
                } else {
                    DispatchMouseEventType::MouseReleased
                };
                let (px, py) = self.point(*x, *y);
                let mut p = DispatchMouseEventParams::new(kind, px, py);
                p.button = Some(button(*b));
                p.click_count = Some(i64::from((*click_count).clamp(1, 3)));
                p.modifiers = Some(i64::from(*modifiers));
                page.execute(p).await.map(|_| ())
            }
            UserInput::Wheel {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                let (px, py) = self.point(*x, *y);
                let mut p =
                    DispatchMouseEventParams::new(DispatchMouseEventType::MouseWheel, px, py);
                p.delta_x = Some(*delta_x);
                p.delta_y = Some(*delta_y);
                page.execute(p).await.map(|_| ())
            }
            UserInput::KeyDown {
                key,
                code,
                modifiers,
            }
            | UserInput::KeyUp {
                key,
                code,
                modifiers,
            } => {
                let down = matches!(event, UserInput::KeyDown { .. });
                let k = input::key_for(key, i64::from(*modifiers));
                let kind = match (down, &k.text) {
                    (false, _) => DispatchKeyEventType::KeyUp,
                    (true, Some(_)) => DispatchKeyEventType::KeyDown,
                    (true, None) => DispatchKeyEventType::RawKeyDown,
                };
                let mut p = DispatchKeyEventParams::new(kind);
                p.key = Some(k.key.clone());
                p.code = Some(if code.is_empty() {
                    k.code.clone()
                } else {
                    code.clone()
                });
                p.windows_virtual_key_code = Some(k.key_code);
                p.native_virtual_key_code = Some(k.key_code);
                p.modifiers = Some(i64::from(*modifiers));
                if down {
                    p.text = k.text.clone();
                    p.unmodified_text = k.text.clone();
                }
                page.execute(p).await.map(|_| ())
            }
            UserInput::Text { text } => page
                .execute(InsertTextParams::new(text.clone()))
                .await
                .map(|_| ()),
        };
        self.events
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        r.map_err(|e| e.to_string())
    }
}
