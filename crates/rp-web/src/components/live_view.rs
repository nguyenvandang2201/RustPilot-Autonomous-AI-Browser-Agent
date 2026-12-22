use leptos::prelude::*;
use rp_protocol::Highlight;

use crate::view;

/// The browser as the agent sees it now, with the element it acts on outlined in red.
#[component]
pub fn LiveView(
    frame: RwSignal<Option<String>>,
    highlight: RwSignal<Option<Highlight>>,
) -> impl IntoView {
    view! {
        <Show
            when=move || frame.with(Option::is_some)
            fallback=|| view! { <div class="screen placeholder">"Waiting for the browser…"</div> }
        >
            <div class="screen">
                <div class="frame">
                    <img src=move || frame.get().unwrap_or_default() alt="Live view of the browser" />
                    {move || {
                        highlight
                            .get()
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
