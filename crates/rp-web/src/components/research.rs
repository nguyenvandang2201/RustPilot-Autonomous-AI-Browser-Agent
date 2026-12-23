//! A research task: its researchers (sub-tasks), the findings they record and the report.

use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use rp_core::TaskId;
use rp_protocol::{FindingView, ReportFormat, TaskSummary};

use super::TaskRow;
use crate::{api, socket, view};

/// Adds findings that are not in the list yet, keeping it ordered by number.
pub fn merge_findings(list: &mut Vec<FindingView>, more: impl IntoIterator<Item = FindingView>) {
    for f in more {
        if !list.iter().any(|x| x.n == f.n) {
            list.push(f);
        }
    }
    list.sort_by_key(|f| f.n);
}

#[component]
pub fn ResearchPanel(
    id: TaskId,
    /// Findings, also filled by the page from the socket as they come.
    findings: RwSignal<Vec<FindingView>>,
    /// The task has ended: the report can be downloaded.
    finished: Signal<bool>,
) -> impl IntoView {
    let children = RwSignal::new(Vec::<TaskSummary>::new());
    let error = RwSignal::new(None::<String>);

    let watch_key = socket::watch(Rc::new(move |t: &TaskSummary| {
        children.try_update(|list| view::upsert_child(list, id, t.clone()));
    }));
    on_cleanup(move || socket::unwatch(watch_key));

    let load = move || {
        spawn_local(async move {
            match api::children(id).await {
                Ok(list) => {
                    children.try_update(|c| {
                        for t in list {
                            view::upsert_child(c, id, t);
                        }
                    });
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
            match api::findings(id).await {
                Ok(list) => {
                    findings.try_update(|f| merge_findings(f, list));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };
    load();
    // Once the task ends, read everything again: nothing more comes over the socket.
    Effect::watch(
        move || finished.get(),
        move |done, _, _| {
            if *done {
                load();
            }
        },
        false,
    );

    view! {
        <div class="research">
            {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
            <Show when=move || finished.get()>
                <div class="exports">
                    <span>"Report:"</span>
                    {ReportFormat::ALL
                        .into_iter()
                        .map(|f| {
                            view! {
                                <a class="button" href=api::report_url(id, f) download="">
                                    {f.as_str().to_uppercase()}
                                </a>
                            }
                        })
                        .collect_view()}
                </div>
            </Show>
            <h2>
                "Researchers "
                <span class="count">{move || children.with(Vec::len)}</span>
            </h2>
            <Show
                when=move || children.with(|c| !c.is_empty())
                fallback=|| view! { <p class="empty">"No researcher has started yet."</p> }
            >
                <ul class="task-list">
                    <For
                        each=move || children.get()
                        key=|t| (t.id, t.state, t.steps)
                        children=|t| view! { <TaskRow task=t /> }
                    />
                </ul>
            </Show>
            <h2>"Findings " <span class="count">{move || findings.with(Vec::len)}</span></h2>
            <Show
                when=move || findings.with(|f| !f.is_empty())
                fallback=|| view! { <p class="empty">"No findings yet."</p> }
            >
                <table class="findings">
                    <thead>
                        <tr>
                            <th>"#"</th>
                            <th>"Claim and quote"</th>
                            <th>"Source"</th>
                            <th>"Confidence"</th>
                            <th>"By"</th>
                        </tr>
                    </thead>
                    <tbody>
                        <For
                            each=move || findings.get()
                            key=|f| f.n
                            children=|f| {
                                let label = view::source_label(&f.source_url);
                                let source = if view::is_web_url(&f.source_url) {
                                    view! {
                                        <a
                                            href=f.source_url.clone()
                                            target="_blank"
                                            rel="noopener noreferrer"
                                            title=f.source_title.clone()
                                        >
                                            {label}
                                        </a>
                                    }
                                        .into_any()
                                } else {
                                    view! { <span>{label}</span> }.into_any()
                                };
                                view! {
                                    <tr>
                                        <td>{f.n}</td>
                                        <td>
                                            <div>{f.claim.clone()}</div>
                                            <q>{f.evidence_quote.clone()}</q>
                                        </td>
                                        <td>{source}</td>
                                        <td>{view::fmt_confidence(f.confidence)}</td>
                                        <td>{f.agent.clone()}</td>
                                    </tr>
                                }
                            }
                        />
                    </tbody>
                </table>
            </Show>
        </div>
    }
}
