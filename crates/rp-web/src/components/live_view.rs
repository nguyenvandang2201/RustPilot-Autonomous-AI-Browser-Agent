use leptos::prelude::*;
use rp_core::{PointerButton, TaskId, UserInput};
use rp_protocol::{ClientMsg, Highlight};
use wasm_bindgen::JsCast as _;

use crate::{socket, view};

/// Mouse moves sent at most this often while the user drives the browser.
const MOVE_EVERY_MS: f64 = 40.0;

fn button(b: i16) -> PointerButton {
    match b {
        1 => PointerButton::Middle,
        2 => PointerButton::Right,
        _ => PointerButton::Left,
    }
}

fn position(ev: &web_sys::MouseEvent) -> Option<(f64, f64)> {
    let el = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let r = el.get_bounding_client_rect();
    Some(view::pointer_fraction(
        (f64::from(ev.client_x()), f64::from(ev.client_y())),
        (r.left(), r.top(), r.width(), r.height()),
    ))
}

fn mouse_mods(ev: &web_sys::MouseEvent) -> u8 {
    view::modifiers(ev.alt_key(), ev.ctrl_key(), ev.meta_key(), ev.shift_key())
}

/// The browser as the agent sees it now, with the element it acts on outlined in red.
/// While `driving`, the user's mouse and keyboard on the picture go to the browser.
#[component]
pub fn LiveView(
    task: TaskId,
    frame: RwSignal<Option<String>>,
    highlight: RwSignal<Option<Highlight>>,
    #[prop(into)] driving: Signal<bool>,
) -> impl IntoView {
    let last_move = StoredValue::new(0.0f64);
    let send = move |input: UserInput| {
        if driving.get_untracked() {
            socket::send(&ClientMsg::Input {
                task_id: task,
                input,
            });
        }
    };
    let on_move = move |ev: web_sys::MouseEvent| {
        let now = js_sys::Date::now();
        if now - last_move.get_value() < MOVE_EVERY_MS {
            return;
        }
        last_move.set_value(now);
        if let Some((x, y)) = position(&ev) {
            send(UserInput::MouseMove {
                x,
                y,
                modifiers: mouse_mods(&ev),
            });
        }
    };
    let on_down = move |ev: web_sys::MouseEvent| {
        if !driving.get_untracked() {
            return;
        }
        ev.prevent_default();
        if let Some(el) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = el.focus();
        }
        if let Some((x, y)) = position(&ev) {
            send(UserInput::MouseDown {
                x,
                y,
                button: button(ev.button()),
                click_count: u8::try_from(ev.detail().clamp(1, 3)).unwrap_or(1),
                modifiers: mouse_mods(&ev),
            });
        }
    };
    let on_up = move |ev: web_sys::MouseEvent| {
        if let Some((x, y)) = position(&ev) {
            send(UserInput::MouseUp {
                x,
                y,
                button: button(ev.button()),
                click_count: u8::try_from(ev.detail().clamp(1, 3)).unwrap_or(1),
                modifiers: mouse_mods(&ev),
            });
        }
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        if !driving.get_untracked() {
            return;
        }
        ev.prevent_default();
        if let Some((x, y)) = position(&ev) {
            send(UserInput::Wheel {
                x,
                y,
                delta_x: ev.delta_x(),
                delta_y: ev.delta_y(),
            });
        }
    };
    let key = move |ev: web_sys::KeyboardEvent, down: bool| {
        if !driving.get_untracked() {
            return;
        }
        // The keys go to the remote page, not to this one (Tab, Backspace, shortcuts).
        ev.prevent_default();
        let modifiers = view::modifiers(ev.alt_key(), ev.ctrl_key(), ev.meta_key(), ev.shift_key());
        let (key, code) = (ev.key(), ev.code());
        send(if down {
            UserInput::KeyDown {
                key,
                code,
                modifiers,
            }
        } else {
            UserInput::KeyUp {
                key,
                code,
                modifiers,
            }
        });
    };
    let on_paste = move |ev: web_sys::ClipboardEvent| {
        if !driving.get_untracked() {
            return;
        }
        ev.prevent_default();
        if let Some(text) = ev.clipboard_data().and_then(|d| d.get_data("text").ok())
            && !text.is_empty()
        {
            send(UserInput::Text { text });
        }
    };

    view! {
        <Show
            when=move || frame.with(Option::is_some)
            fallback=|| view! { <div class="screen placeholder">"Waiting for the browser…"</div> }
        >
            <div class="screen" class:driving=move || driving.get()>
                <div
                    class="frame"
                    tabindex="0"
                    on:mousemove=on_move
                    on:mousedown=on_down
                    on:mouseup=on_up
                    on:wheel=on_wheel
                    on:keydown=move |ev| key(ev, true)
                    on:keyup=move |ev| key(ev, false)
                    on:paste=on_paste
                    on:contextmenu=move |ev: web_sys::MouseEvent| {
                        if driving.get_untracked() {
                            ev.prevent_default();
                        }
                    }
                >
                    <img
                        src=move || frame.get().unwrap_or_default()
                        alt="Live view of the browser"
                        draggable="false"
                    />
                    {move || {
                        highlight
                            .get()
                            .filter(|_| !driving.get())
                            .map(|h| view! { <div class="mark" style=view::overlay_style(&h)></div> })
                    }}
                </div>
            </div>
        </Show>
    }
}

/// A screenshot stored after a step.
#[component]
pub fn ScreenshotView(src: String, step: u32) -> impl IntoView {
    view! {
        <div class="screen">
            <div class="frame">
                <img src=src alt=format!("The page after step {step}") />
            </div>
        </div>
    }
}
