use leptos::prelude::*;
use leptos::task::spawn_local;
use rp_core::TaskId;
use rp_protocol::{ApprovalDecision, PendingApproval, Role};

use crate::components::now_ms;
use crate::{api, auth, view};

/// An action waiting for the user: the page with the element outlined, what the agent wants
/// to do and why, the value it would type (which can be changed), a note for the agent, and
/// how long until it counts as refused.
#[component]
pub fn ApprovalCard(task: TaskId, approval: PendingApproval) -> impl IntoView {
    let session = auth::session();
    let can_decide = move || session.can(Role::Operator);
    let original = approval.value.clone();
    let value = RwSignal::new(approval.value.clone().unwrap_or_default());
    let note = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let now = RwSignal::new(now_ms());
    let ticker = set_interval_with_handle(
        move || {
            now.try_set(now_ms());
        },
        std::time::Duration::from_millis(500),
    )
    .ok();
    on_cleanup(move || {
        if let Some(t) = ticker {
            t.clear();
        }
    });

    let id = approval.id.clone();
    let decide = move |approve: bool| {
        let id = id.clone();
        let decision = ApprovalDecision {
            approve,
            value: if approve {
                view::edited_value(original.as_deref(), &value.get_untracked())
            } else {
                None
            },
            note: view::note_of(&note.get_untracked()),
        };
        busy.set(true);
        spawn_local(async move {
            match api::decide(task, &id, &decision).await {
                Ok(()) => {
                    error.try_set(None);
                }
                Err(e) => {
                    error.try_set(Some(e));
                    busy.try_set(false);
                }
            }
        });
    };
    let allow = decide.clone();
    let refuse = decide;
    let expires = approval.expires_ms;
    let risk = format!("{:?}", approval.risk).to_lowercase();
    let shot = approval
        .screenshot
        .then(|| api::approval_screenshot_url(task, &approval.id));
    let has_value = approval.value.is_some();

    view! {
        <div class=format!("approval-box risk-{risk}")>
            {shot.map(|src| view! { <img class="approval-shot" src=src alt="The page, with the element outlined" /> })}
            <div class="approval-text">
                <div class="approval-title">
                    <strong>"Approval needed: "</strong>
                    {approval.summary.clone()}
                    <span class=format!("risk risk-{risk}")>{risk.clone()}" risk"</span>
                </div>
                <div class="why">{approval.reason.clone()}</div>
                <div class="where">{approval.page_url.clone()}</div>
                <div class="left">{move || view::time_left(expires, now.get())}</div>
                <Show when=move || has_value>
                    <label class="field">
                        "Value it will type"
                        <textarea
                            rows="2"
                            prop:value=move || value.get()
                            on:input=move |ev| value.set(event_target_value(&ev))
                            disabled=move || !can_decide()
                        ></textarea>
                    </label>
                </Show>
                <Show when=can_decide>
                    <label class="field">
                        "Note for the agent (optional)"
                        <input
                            type="text"
                            maxlength="1000"
                            prop:value=move || note.get()
                            on:input=move |ev| note.set(event_target_value(&ev))
                        />
                    </label>
                </Show>
                {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            </div>
            <Show
                when=can_decide
                fallback=|| view! { <div class="controls muted">"An operator decides."</div> }
            >
                <div class="controls">
                    <button
                        class="primary"
                        disabled=move || busy.get()
                        on:click={
                            let allow = allow.clone();
                            move |_| allow(true)
                        }
                    >
                        "Allow"
                    </button>
                    <button
                        class="danger"
                        disabled=move || busy.get()
                        on:click={
                            let refuse = refuse.clone();
                            move |_| refuse(false)
                        }
                    >
                        "Refuse"
                    </button>
                </div>
            </Show>
        </div>
    }
}
