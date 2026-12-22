use leptos::prelude::*;
use rp_protocol::{TaskState, TaskSummary};

use crate::view;

#[component]
pub fn StateBadge(state: TaskState) -> impl IntoView {
    view! {
        <span class=format!("badge {}", state.as_str())>{view::state_label(state)}</span>
    }
}

/// One task in a list, linking to its page.
#[component]
pub fn TaskRow(task: TaskSummary) -> impl IntoView {
    let href = format!("/tasks/{}", task.id);
    let meta = format!(
        "{} steps · {} · {}",
        task.steps,
        view::fmt_cost(task.cost_usd),
        view::fmt_ago(super::now_ms(), task.created_ms)
    );
    view! {
        <li class="task-row">
            <a href=href>
                <StateBadge state=task.state />
                <span class="task-prompt">{view::short(&task.prompt, 140)}</span>
                <span class="task-meta">{meta}</span>
            </a>
        </li>
    }
}
