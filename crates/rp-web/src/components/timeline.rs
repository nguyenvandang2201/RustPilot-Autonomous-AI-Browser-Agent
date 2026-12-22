use leptos::prelude::*;
use rp_protocol::{ActionView, StepView};

use crate::view;

/// Every step: what the model thought, what it did and what came of it.
#[component]
pub fn Timeline(steps: RwSignal<Vec<StepView>>, selected: RwSignal<Option<u32>>) -> impl IntoView {
    view! {
        <Show
            when=move || steps.with(|s| !s.is_empty())
            fallback=|| view! { <p class="empty">"No steps yet."</p> }
        >
            <ol class="timeline">
                <For
                    each=move || steps.get()
                    key=|s| {
                        (
                            s.step,
                            s.thoughts.len(),
                            s.actions.iter().filter(|a| a.is_error.is_some()).count(),
                            s.actions.len(),
                            s.notes.len(),
                            s.duration_ms,
                            s.screenshot,
                        )
                    }
                    children=move |s| view! { <StepCard step=s selected=selected /> }
                />
            </ol>
        </Show>
    }
}

#[component]
fn StepCard(step: StepView, selected: RwSignal<Option<u32>>) -> impl IntoView {
    let n = step.step;
    let mut meta = Vec::new();
    if let Some(d) = step.duration_ms {
        meta.push(view::fmt_duration(d));
    }
    if step.tokens_in + step.tokens_out > 0 {
        meta.push(format!(
            "{} in / {} out",
            view::fmt_tokens(step.tokens_in),
            view::fmt_tokens(step.tokens_out)
        ));
    }
    if step.cost_usd > 0.0 {
        meta.push(view::fmt_cost(step.cost_usd));
    }
    let place = step
        .title
        .clone()
        .filter(|t| !t.is_empty())
        .or(step.url.clone())
        .unwrap_or_default();
    let has_picture = step.screenshot;
    view! {
        <li class="step" class:selected=move || selected.get() == Some(n)>
            <button
                class="step-head"
                title=step.url.clone().unwrap_or_default()
                on:click=move |_| {
                    if has_picture {
                        selected.set(Some(n));
                    }
                }
            >
                <span class="step-n">{format!("Step {n}")}</span>
                <span class="step-place">{view::short(&place, 80)}</span>
                <span class="step-meta">{meta.join(" · ")}</span>
            </button>
            {step
                .thoughts
                .into_iter()
                .map(|t| view! { <p class="thought">{t}</p> })
                .collect_view()}
            <ul class="actions">
                {step.actions.into_iter().map(|a| view! { <ActionRow action=a /> }).collect_view()}
            </ul>
            {(!step.notes.is_empty())
                .then(|| {
                    view! {
                        <ul class="notes">
                            {step
                                .notes
                                .into_iter()
                                .map(|note| view! { <li>{note}</li> })
                                .collect_view()}
                        </ul>
                    }
                })}
        </li>
    }
}

#[component]
fn ActionRow(action: ActionView) -> impl IntoView {
    let status = match action.is_error {
        None => "running",
        Some(true) => "error",
        Some(false) => "ok",
    };
    let input = view::input_summary(&action.input);
    view! {
        <li class=format!("action {status}")>
            <div class="action-call">
                <code class="action-name">{action.name.clone()}</code>
                <span class="action-input">{input}</span>
                {action
                    .approved
                    .map(|ok| {
                        view! {
                            <span class=if ok { "approval yes" } else { "approval no" }>
                                {if ok { "approved" } else { "refused" }}
                            </span>
                        }
                    })}
                {action.duration_ms.map(|d| view! { <span class="dur">{view::fmt_duration(d)}</span> })}
            </div>
            {action
                .summary
                .map(|s| view! { <div class="action-result">{view::short(&s, 400)}</div> })}
        </li>
    }
}
