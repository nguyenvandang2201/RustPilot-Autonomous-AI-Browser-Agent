use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use rp_protocol::{TaskState, TaskSummary};

use crate::components::TaskRow;
use crate::{api, socket, view};

/// Tasks that are running or waiting, and the latest finished ones, kept up to date.
#[component]
pub fn Dashboard() -> impl IntoView {
    let tasks = RwSignal::new(Vec::<TaskSummary>::new());
    let error = RwSignal::new(None::<String>);
    let loaded = RwSignal::new(false);

    let key = socket::watch(Rc::new(move |t: &TaskSummary| {
        tasks.try_update(|list| view::upsert(list, t.clone()));
    }));
    on_cleanup(move || socket::unwatch(key));
    spawn_local(async move {
        match api::list_tasks(None, "", None, 100).await {
            Ok(list) => {
                tasks.try_update(|all| {
                    for t in list.tasks {
                        // An update that came over the socket first is newer.
                        if !all.iter().any(|x| x.id == t.id) {
                            view::upsert(all, t);
                        }
                    }
                });
            }
            Err(e) => {
                error.try_set(Some(e));
            }
        }
        loaded.try_set(true);
    });

    let active = move || {
        tasks.with(|l| {
            l.iter()
                .filter(|t| view::is_active(t.state))
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let recent = move || {
        tasks.with(|l| {
            l.iter()
                .filter(|t| !view::is_active(t.state))
                .take(15)
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let count = move |s: TaskState| tasks.with(|l| l.iter().filter(|t| t.state == s).count());
    let row_key = |t: &TaskSummary| (t.id, t.state.as_str(), t.steps, t.tokens_out);

    view! {
        <section class="page">
            <div class="page-head">
                <h1>"Dashboard"</h1>
                <a class="button primary" href="/new">"New task"</a>
            </div>
            {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            <div class="stats">
                <div class="stat">
                    <span class="n">{move || count(TaskState::Running)}</span>
                    " running"
                </div>
                <div class="stat">
                    <span class="n">{move || count(TaskState::Queued)}</span>
                    " queued"
                </div>
                <div class="stat">
                    <span class="n">{move || count(TaskState::Paused)}</span>
                    " paused"
                </div>
                <div class="stat">
                    <span class="n">{move || count(TaskState::Succeeded)}</span>
                    " succeeded"
                </div>
                <div class="stat">
                    <span class="n">
                        {move || count(TaskState::Failed) + count(TaskState::Cancelled)}
                    </span>
                    " failed or cancelled"
                </div>
            </div>
            <h2>"Now"</h2>
            <Show
                when=move || !active().is_empty()
                fallback=move || {
                    view! {
                        <p class="empty">
                            {move || if loaded.get() { "Nothing is running." } else { "Loading…" }}
                        </p>
                    }
                }
            >
                <ul class="task-list">
                    <For each=active key=row_key children=|t| view! { <TaskRow task=t /> } />
                </ul>
            </Show>
            <h2>"Recently finished"</h2>
            <Show
                when=move || !recent().is_empty()
                fallback=|| view! { <p class="empty">"No finished tasks yet."</p> }
            >
                <ul class="task-list">
                    <For each=recent key=row_key children=|t| view! { <TaskRow task=t /> } />
                </ul>
                <p>
                    <a href="/history">"All tasks →"</a>
                </p>
            </Show>
        </section>
    }
}
