use std::rc::Rc;
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use rp_protocol::{InboxItem, TaskSummary};

use crate::components::ApprovalCard;
use crate::{api, socket};

/// Every action waiting for approval, across tasks, oldest first.
#[component]
pub fn Approvals() -> impl IntoView {
    let items = RwSignal::new(Vec::<InboxItem>::new());
    let error = RwSignal::new(None::<String>);
    let loaded = RwSignal::new(false);

    let refresh = move || {
        spawn_local(async move {
            match api::inbox().await {
                Ok(list) => {
                    items.try_set(list);
                    error.try_set(None);
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
            loaded.try_set(true);
        });
    };
    refresh();
    // A task that changes state may have asked or stopped waiting.
    let key = socket::watch(Rc::new(move |_: &TaskSummary| refresh()));
    let poll = set_interval_with_handle(refresh, Duration::from_secs(5)).ok();
    on_cleanup(move || {
        socket::unwatch(key);
        if let Some(p) = poll {
            p.clear();
        }
    });

    view! {
        <section class="page approvals">
            <h1>"Approvals"</h1>
            {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            <Show when=move || loaded.get() && items.with(Vec::is_empty)>
                <p class="empty">"Nothing is waiting for approval."</p>
            </Show>
            <For
                each=move || items.get()
                key=|i| (i.task_id, i.approval.id.clone())
                children=move |i| {
                    view! {
                        <div class="inbox-item">
                            <a href=format!("/tasks/{}", i.task_id)>{i.prompt.clone()}</a>
                            <ApprovalCard task=i.task_id approval=i.approval.clone() />
                        </div>
                    }
                }
            />
        </section>
    }
}
