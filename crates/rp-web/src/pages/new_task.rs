use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::use_navigate;
use rp_protocol::{CreateTask, TaskKind};

use crate::{api, view};

/// A form for a new task; on success it opens the task's page.
#[component]
pub fn NewTask() -> impl IntoView {
    let prompt = RwSignal::new(String::new());
    let start_url = RwSignal::new(String::new());
    let max_steps = RwSignal::new(String::new());
    let minutes = RwSignal::new(String::new());
    let max_cost = RwSignal::new(String::new());
    let research = RwSignal::new(false);
    let researchers = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let navigate = use_navigate();

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let request = (|| -> Result<CreateTask, String> {
            let minutes: Option<u64> =
                view::parse_optional(&minutes.get_untracked(), "Time limit")?;
            Ok(CreateTask {
                prompt: prompt.get_untracked(),
                start_url: Some(start_url.get_untracked()).filter(|u| !u.trim().is_empty()),
                max_steps: view::parse_optional(&max_steps.get_untracked(), "Steps")?,
                max_duration_secs: minutes.map(|m| m.saturating_mul(60)),
                max_cost_usd: view::parse_optional(&max_cost.get_untracked(), "Cost limit")?,
                mode: research.get_untracked().then_some(TaskKind::Research),
                researchers: if research.get_untracked() {
                    view::parse_optional(&researchers.get_untracked(), "Researchers")?
                } else {
                    None
                },
                ..CreateTask::default()
            })
        })();
        let request = match request {
            Ok(r) => r,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        busy.set(true);
        let navigate = navigate.clone();
        spawn_local(async move {
            match api::create_task(&request).await {
                Ok(task) => navigate(&format!("/tasks/{}", task.id), Default::default()),
                Err(e) => {
                    error.try_set(Some(e));
                    busy.try_set(false);
                }
            }
        });
    };

    view! {
        <section class="page narrow">
            <div class="page-head">
                <h1>"New task"</h1>
            </div>
            <form class="new-task" on:submit=submit>
                <label for="prompt">"What should the agent do?"</label>
                <textarea
                    id="prompt"
                    rows="5"
                    required
                    placeholder="Find the cheapest flight from Hanoi to Da Nang next Friday and tell me the price."
                    prop:value=move || prompt.get()
                    on:input=move |ev| prompt.set(event_target_value(&ev))
                ></textarea>
                <label class="check">
                    <input
                        type="checkbox"
                        prop:checked=move || research.get()
                        on:change=move |ev| research.set(event_target_checked(&ev))
                    />
                    "Research: several researchers read many sources and write a report in which every sentence cites them"
                </label>
                <Show when=move || research.get()>
                    <label>
                        "Researchers at once"
                        <input
                            type="number"
                            min="1"
                            max="8"
                            placeholder="4"
                            prop:value=move || researchers.get()
                            on:input=move |ev| researchers.set(event_target_value(&ev))
                        />
                    </label>
                </Show>
                <label for="start-url">"Start page (optional)"</label>
                <input
                    id="start-url"
                    type="url"
                    placeholder="https://"
                    prop:value=move || start_url.get()
                    on:input=move |ev| start_url.set(event_target_value(&ev))
                />
                <details>
                    <summary>"Limits"</summary>
                    <div class="limits">
                        <label>
                            "Steps"
                            <input
                                type="number"
                                min="1"
                                max="200"
                                placeholder="40"
                                prop:value=move || max_steps.get()
                                on:input=move |ev| max_steps.set(event_target_value(&ev))
                            />
                        </label>
                        <label>
                            "Minutes"
                            <input
                                type="number"
                                min="1"
                                max="240"
                                placeholder="15"
                                prop:value=move || minutes.get()
                                on:input=move |ev| minutes.set(event_target_value(&ev))
                            />
                        </label>
                        <label>
                            "Cost (USD)"
                            <input
                                type="number"
                                min="0"
                                step="0.1"
                                placeholder="2"
                                prop:value=move || max_cost.get()
                                on:input=move |ev| max_cost.set(event_target_value(&ev))
                            />
                        </label>
                    </div>
                </details>
                {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
                <button class="primary" type="submit" disabled=move || busy.get()>
                    {move || if busy.get() { "Starting…" } else { "Start" }}
                </button>
            </form>
        </section>
    }
}
