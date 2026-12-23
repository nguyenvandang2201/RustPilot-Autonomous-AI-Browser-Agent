use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::use_params_map;
use rp_core::TaskId;
use rp_protocol::{
    ClientMsg, ControlAction, FindingView, Highlight, PendingApproval, Role, ServerMsg, StepView,
    TaskKind, TaskState, TaskSummary, apply_event,
};

use crate::components::{
    ApprovalCard, LiveView, ResearchPanel, ScreenshotView, StateBadge, Timeline, clock, now_ms,
};
use crate::socket::{self, Incoming};
use crate::{api, auth, view};

/// `/tasks/:id`: a new view for every task id.
#[component]
pub fn TaskPage() -> impl IntoView {
    let params = use_params_map();
    move || {
        let id = params
            .with(|p| p.get("id"))
            .and_then(|s| s.parse::<TaskId>().ok());
        match id {
            Some(id) => view! { <TaskView id=id /> }.into_any(),
            None => view! { <p class="empty">"There is no such task."</p> }.into_any(),
        }
    }
}

/// A JPEG as an object URL an `<img>` can show.
fn jpeg_url(bytes: &[u8]) -> Option<String> {
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type("image/jpeg");
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options).ok()?;
    web_sys::Url::create_object_url_with_blob(&blob).ok()
}

fn release(url: Option<String>) {
    if let Some(u) = url {
        let _ = web_sys::Url::revoke_object_url(&u);
    }
}

#[component]
fn TaskView(id: TaskId) -> impl IntoView {
    let summary = RwSignal::new(None::<TaskSummary>);
    let start_url = RwSignal::new(None::<String>);
    let steps = RwSignal::new(Vec::<StepView>::new());
    let approvals = RwSignal::new(Vec::<PendingApproval>::new());
    let frame = RwSignal::new(None::<String>);
    let highlight = RwSignal::new(None::<Highlight>);
    let selected = RwSignal::new(None::<u32>);
    let error = RwSignal::new(None::<String>);
    let missing = RwSignal::new(false);
    let findings = RwSignal::new(Vec::<FindingView>::new());
    // Who drives the browser instead of the agent, if anyone.
    let taken_by = RwSignal::new(None::<String>);
    let session = auth::session();
    let operator = move || session.can(Role::Operator);
    let me = move || {
        session
            .me
            .with(|m| m.as_ref().map(|m| m.username.clone()))
            .unwrap_or_default()
    };
    // Mine when the holder's name starts with my user name (a token adds its name).
    let driving = Signal::derive(move || {
        taken_by.with(|t| {
            t.as_ref()
                .is_some_and(|by| by == &me() || by.starts_with(&format!("{} (", me())))
        })
    });

    let add_approval = move |a: PendingApproval| {
        approvals.try_update(|list| {
            if !list.iter().any(|x| x.id == a.id) {
                list.push(a);
            }
        });
    };

    let key = socket::subscribe(
        id,
        Rc::new(move |incoming: Incoming<'_>| match incoming {
            Incoming::Frame(jpeg) => {
                if let Some(url) = jpeg_url(jpeg) {
                    let old = frame.try_update(|f| f.replace(url)).flatten();
                    release(old);
                }
            }
            Incoming::Msg(ServerMsg::Event { event }) => {
                steps.try_update(|s| {
                    apply_event(s, event);
                });
            }
            Incoming::Msg(ServerMsg::Task { task }) => {
                summary.try_set(Some(task.clone()));
                if task.state.is_final() {
                    highlight.try_set(None);
                    approvals.try_set(Vec::new());
                    taken_by.try_set(None);
                }
            }
            Incoming::Msg(ServerMsg::Approval { approval, .. }) => add_approval(approval.clone()),
            Incoming::Msg(ServerMsg::ApprovalClosed { approval_id, .. }) => {
                approvals.try_update(|l| l.retain(|a| &a.id != approval_id));
            }
            Incoming::Msg(ServerMsg::Highlight { highlight: h, .. }) => {
                highlight.try_set(*h);
            }
            Incoming::Msg(ServerMsg::Takeover { active, by, .. }) => {
                taken_by.try_set(if *active { by.clone() } else { None });
            }
            Incoming::Msg(ServerMsg::Finding { finding, .. }) => {
                findings.try_update(|f| {
                    crate::components::merge_findings(f, [finding.clone()]);
                });
            }
            Incoming::Msg(_) => {}
        }),
    );
    // Updates of every task: this page keeps the one it shows.
    let watch_key = socket::watch(Rc::new(move |t: &TaskSummary| {
        if t.id == id {
            summary.try_set(Some(t.clone()));
        }
    }));
    on_cleanup(move || {
        socket::unsubscribe(id, key);
        socket::unwatch(watch_key);
        release(frame.try_get_untracked().flatten());
    });

    spawn_local(async move {
        match api::get_task(id).await {
            Ok(detail) => {
                // A newer copy may have come over the socket already.
                summary.try_update(|s| {
                    if s.is_none() {
                        *s = Some(detail.summary.clone());
                    }
                });
                start_url.try_set(detail.spec.start_url.clone());
                for a in detail.pending_approvals {
                    add_approval(a);
                }
            }
            Err(e) => {
                if e == "not found" {
                    missing.try_set(true);
                } else {
                    error.try_set(Some(e));
                }
            }
        }
    });

    let state = move || summary.with(|s| s.as_ref().map(|s| s.state));
    let active = move || state().is_some_and(view::is_active);
    let research =
        move || summary.with(|s| s.as_ref().is_some_and(|t| t.kind == TaskKind::Research));
    let parent = move || summary.with(|s| s.as_ref().and_then(|t| t.parent_id));
    let finished = Signal::derive(move || state().is_some_and(TaskState::is_final));
    let act = move |action: ControlAction| {
        spawn_local(async move {
            if let Err(e) = api::control(id, action).await {
                error.try_set(Some(e));
            } else {
                error.try_set(None);
            }
        });
    };
    let take_over = move |active: bool| {
        socket::send(&ClientMsg::Takeover {
            task_id: id,
            active,
        });
    };

    // The screenshot to show: the step picked in the timeline, or (once finished) the last.
    let shown_step = move || {
        let picked = selected.get();
        steps.with(|s| {
            let with_picture = |n: u32| s.iter().any(|x| x.step == n && x.screenshot);
            match picked {
                Some(n) if with_picture(n) => Some(n),
                _ if active() => None,
                _ => s.iter().rev().find(|x| x.screenshot).map(|x| x.step),
            }
        })
    };
    let pictures = move || {
        steps.with(|s| {
            s.iter()
                .filter(|x| x.screenshot)
                .map(|x| x.step)
                .collect::<Vec<_>>()
        })
    };
    let step_by = move |delta: i64| {
        let list = pictures();
        let Some(current) = shown_step() else {
            if let Some(last) = list.last() {
                selected.set(Some(*last));
            }
            return;
        };
        if let Some(i) = list.iter().position(|n| *n == current) {
            let next = i64::try_from(i).unwrap_or(0) + delta;
            if let Some(n) = usize::try_from(next).ok().and_then(|j| list.get(j)) {
                selected.set(Some(*n));
            }
        }
    };

    view! {
        <Show
            when=move || !missing.get()
            fallback=|| view! { <p class="empty">"There is no such task."</p> }
        >
            <section class="page task">
                <div class="task-head">
                    <div class="task-title">
                        {move || state().map(|s| view! { <StateBadge state=s /> })}
                        <h1>{move || summary.with(|s| s.as_ref().map(|s| s.prompt.clone()))}</h1>
                    </div>
                    <div class="controls">
                        <Show when=move || operator() && active() && taken_by.with(Option::is_none)>
                            <button
                                title="Drive the browser yourself (log in, solve a CAPTCHA); the agent waits"
                                on:click=move |_| take_over(true)
                            >
                                "Take over"
                            </button>
                        </Show>
                        <Show when=move || driving.get()>
                            <button class="primary" on:click=move |_| take_over(false)>
                                "Hand back to the agent"
                            </button>
                        </Show>
                        <Show when=move || operator() && state().is_some_and(view::can_pause)>
                            <button on:click=move |_| act(ControlAction::Pause)>"Pause"</button>
                        </Show>
                        <Show when=move || operator() && state().is_some_and(view::can_resume)>
                            <button class="primary" on:click=move |_| act(ControlAction::Resume)>
                                "Resume"
                            </button>
                        </Show>
                        <Show when=move || operator() && state().is_some_and(view::can_cancel)>
                            <button class="danger" on:click=move |_| act(ControlAction::Cancel)>
                                "Cancel"
                            </button>
                        </Show>
                    </div>
                </div>
                <p class="task-meta">
                    {move || {
                        summary
                            .with(|s| {
                                s.as_ref()
                                    .map(|t| {
                                        let mut parts = vec![
                                            format!("{} steps", t.steps),
                                            format!(
                                                "{} in / {} out tokens",
                                                view::fmt_tokens(t.tokens_in),
                                                view::fmt_tokens(t.tokens_out),
                                            ),
                                            view::fmt_cost(t.cost_usd),
                                            format!("created {}", clock(t.created_ms)),
                                        ];
                                        if let Some(ms) = view::run_time(t, now_ms())
                                            && t.finished_ms.is_some()
                                        {
                                            parts.push(format!("ran {}", view::fmt_duration(ms)));
                                        }
                                        parts.join(" · ")
                                    })
                            })
                    }}
                    {move || start_url.get().map(|u| view! { " · starts at " <code>{u}</code> })}
                    {move || {
                        parent()
                            .map(|p| {
                                view! {
                                    " · sub-task of "
                                    <a href=format!("/tasks/{p}")>"a research task"</a>
                                }
                            })
                    }}
                </p>
                {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
                {move || {
                    taken_by
                        .get()
                        .map(|by| {
                            view! {
                                <p class="takeover-note">
                                    {if driving.get() {
                                        "You have the browser: click and type on the live view. The agent waits until you hand it back.".to_owned()
                                    } else {
                                        format!("{by} has taken over the browser; the agent waits.")
                                    }}
                                </p>
                            }
                        })
                }}
                <For
                    each=move || approvals.get()
                    key=|a| a.id.clone()
                    children=move |a| view! { <ApprovalCard task=id approval=a /> }
                />
                {move || {
                    summary
                        .with(|s| {
                            let t = s.as_ref()?;
                            match t.state {
                                TaskState::Succeeded => {
                                    Some(
                                        view! {
                                            <div class="result ok">
                                                <strong>
                                                    {if t.kind == TaskKind::Research {
                                                        "Report"
                                                    } else {
                                                        "Answer"
                                                    }}
                                                </strong>
                                                <p>{t.answer.clone().unwrap_or_default()}</p>
                                            </div>
                                        }
                                            .into_any(),
                                    )
                                }
                                TaskState::Failed | TaskState::Cancelled => {
                                    Some(
                                        view! {
                                            <div class="result bad">
                                                <strong>"Not done"</strong>
                                                <p>
                                                    {t
                                                        .failure
                                                        .as_ref()
                                                        .map(view::failure_text)
                                                        .unwrap_or_default()}
                                                </p>
                                                {t
                                                    .answer
                                                    .clone()
                                                    .map(|a| view! { <p class="partial">{a}</p> })}
                                            </div>
                                        }
                                            .into_any(),
                                    )
                                }
                                _ => None,
                            }
                        })
                }}
                <div class="task-body">
                    <div class="left">
                        <Show
                            when=move || !research()
                            fallback=move || {
                                view! {
                                    <ResearchPanel id=id findings=findings finished=finished />
                                }
                            }
                        >
                        <div class="screen-head">
                            <span>
                                {move || match shown_step() {
                                    Some(n) => format!("After step {n}"),
                                    None if active() => "Live".to_owned(),
                                    None => "No screenshots".to_owned(),
                                }}
                            </span>
                            <span class="controls">
                                <button
                                    disabled=move || pictures().is_empty()
                                    on:click=move |_| step_by(-1)
                                >
                                    "◀"
                                </button>
                                <button
                                    disabled=move || pictures().is_empty()
                                    on:click=move |_| step_by(1)
                                >
                                    "▶"
                                </button>
                                <Show when=move || active() && selected.get().is_some()>
                                    <button on:click=move |_| selected.set(None)>"Back to live"</button>
                                </Show>
                            </span>
                        </div>
                        {move || match shown_step() {
                            Some(n) => {
                                view! { <ScreenshotView src=api::screenshot_url(id, n) step=n /> }
                                    .into_any()
                            }
                            None if active() => {
                                view! {
                                    <LiveView task=id frame=frame highlight=highlight driving=driving />
                                }
                                    .into_any()
                            }
                            None => view! { <div class="screen placeholder">"—"</div> }.into_any(),
                        }}
                        </Show>
                    </div>
                    <div class="right">
                        <h2>"Timeline"</h2>
                        <Timeline steps=steps selected=selected />
                    </div>
                </div>
            </section>
        </Show>
    }
}
