use leptos::prelude::*;
use leptos::task::spawn_local;
use rp_protocol::{TaskState, TaskSummary};

use crate::components::TaskRow;
use crate::{api, view};

/// Every task, searchable, a page at a time.
#[component]
pub fn History() -> impl IntoView {
    let tasks = RwSignal::new(Vec::<TaskSummary>::new());
    let cursor = RwSignal::new(None::<String>);
    let state = RwSignal::new(String::new());
    let query = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);

    let load = move |more: bool| {
        let filter = TaskState::parse(&state.get_untracked());
        let q = query.get_untracked();
        let after = if more { cursor.get_untracked() } else { None };
        busy.set(true);
        spawn_local(async move {
            match api::list_tasks(filter, &q, after.as_deref(), 50).await {
                Ok(page) => {
                    tasks.try_update(|l| {
                        if !more {
                            l.clear();
                        }
                        l.extend(page.tasks);
                    });
                    cursor.try_set(page.next_cursor);
                    error.try_set(None);
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
            busy.try_set(false);
        });
    };
    load(false);

    view! {
        <section class="page">
            <div class="page-head">
                <h1>"History"</h1>
            </div>
            <form
                class="filters"
                on:submit=move |ev| {
                    ev.prevent_default();
                    load(false);
                }
            >
                <input
                    type="search"
                    placeholder="Search the prompts"
                    prop:value=move || query.get()
                    on:input=move |ev| query.set(event_target_value(&ev))
                />
                <select on:change=move |ev| {
                    state.set(event_target_value(&ev));
                    load(false);
                }>
                    <option value="">"All states"</option>
                    {TaskState::ALL
                        .iter()
                        .map(|s| view! { <option value=s.as_str()>{view::state_label(*s)}</option> })
                        .collect_view()}
                </select>
                <button type="submit">"Search"</button>
            </form>
            {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            <Show
                when=move || tasks.with(|t| !t.is_empty())
                fallback=move || {
                    view! {
                        <p class="empty">
                            {move || if busy.get() { "Loading…" } else { "No tasks match." }}
                        </p>
                    }
                }
            >
                <ul class="task-list">
                    <For
                        each=move || tasks.get()
                        key=|t| (t.id, t.state.as_str(), t.steps)
                        children=|t| view! { <TaskRow task=t /> }
                    />
                </ul>
            </Show>
            <Show when=move || cursor.with(Option::is_some)>
                <button class="more" disabled=move || busy.get() on:click=move |_| load(true)>
                    "Load more"
                </button>
            </Show>
        </section>
    }
}
