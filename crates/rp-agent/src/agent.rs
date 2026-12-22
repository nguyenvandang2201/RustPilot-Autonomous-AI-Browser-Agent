//! The agent loop: model turn, tool calls, observations, until an answer or a budget runs out.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rp_core::{
    ContentBlock, EventEnvelope, FailureKind, Human, TaskEvent, TaskId, TaskSpec, TaskStatus,
    ToolCall, ToolOutcome,
};
use rp_llm::{LlmProvider, LlmSession, ModelSettings, SessionSetup, StopReason, Usage, tools};
use serde_json::{Value, json};

use crate::control::{ControlState, TaskControl};
use crate::executor::Executor;
use crate::judge::{Evidence, Judge, Verdict};
use crate::prompt;
use crate::trace::{EventSink, Redactor, TraceWriter};

/// How many times a judge rejection sends the agent back to work.
const JUDGE_RETRIES: u32 = 2;
/// Identical actions in a row before the agent gets a hint.
const LOOP_THRESHOLD: usize = 3;
/// Characters of recent observations the judge sees.
const EVIDENCE_CHARS: usize = 12_000;

/// Everything a run needs besides the browser.
pub struct AgentDeps {
    pub llm: Arc<dyn LlmProvider>,
    pub actor: ModelSettings,
    pub judge: Arc<dyn Judge>,
    /// `None` disables the `ask_human` tool.
    pub human: Option<Arc<dyn Human>>,
    /// Every event goes to these, with secrets already masked.
    pub sinks: Vec<Arc<dyn EventSink>>,
    pub trace: Option<Arc<TraceWriter>>,
    /// Pause, resume and cancel from outside (the web UI); `None` for the CLI.
    pub control: Option<Arc<TaskControl>>,
}

/// The result of a run.
#[derive(Debug, Clone)]
pub struct TaskResult {
    pub task_id: TaskId,
    pub status: TaskStatus,
    pub answer: Option<String>,
    pub steps: u32,
    pub usage: Usage,
}

struct Run<'a> {
    task_id: TaskId,
    deps: &'a AgentDeps,
    seq: u64,
    usage: Usage,
    step: u32,
    recent: VecDeque<String>,
    observations: VecDeque<String>,
    redactor: Redactor,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn summary_of(o: &ToolOutcome) -> String {
    let text = o.joined_text();
    let images = o
        .content
        .iter()
        .filter(|b| matches!(b, ContentBlock::Image { .. }))
        .count();
    let mut s: String = text.chars().take(300).collect();
    if text.chars().count() > 300 {
        s.push('…');
    }
    if images > 0 {
        s.push_str(&format!(" [{images} image]"));
    }
    s
}

/// The values a `type` or `form_input` call enters.
fn entered_value(call: &ToolCall) -> Option<String> {
    match call.name.as_str() {
        "type" => call.input["text"].as_str().map(str::to_owned),
        "form_input" => match &call.input["value"] {
            Value::String(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

impl Run<'_> {
    fn emit(&mut self, event: TaskEvent) {
        let event = self.redactor.scrub(event);
        self.seq += 1;
        let env = EventEnvelope {
            task_id: self.task_id,
            seq: self.seq,
            ts_ms: now_ms(),
            event,
        };
        for s in &self.deps.sinks {
            s.emit(&env);
        }
    }

    fn remember(&mut self, text: String) {
        self.observations.push_back(text);
        let mut total: usize = self.observations.iter().map(String::len).sum();
        while total > EVIDENCE_CHARS && self.observations.len() > 1 {
            if let Some(old) = self.observations.pop_front() {
                total -= old.len();
            }
        }
    }

    fn evidence_text(&self) -> String {
        let joined = self
            .observations
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n---\n");
        let n = joined.chars().count();
        if n > EVIDENCE_CHARS {
            joined.chars().skip(n - EVIDENCE_CHARS).collect()
        } else {
            joined
        }
    }

    /// Runs the calls of one turn in order; after the first failure the rest are not run.
    async fn run_calls(
        &mut self,
        exec: &mut dyn Executor,
        calls: &[ToolCall],
    ) -> Result<Vec<ToolOutcome>, FailureKind> {
        let mut outcomes = Vec::with_capacity(calls.len());
        let mut failed = false;
        for call in calls {
            let started = Instant::now();
            let browser_call = call.toolset.is_some() || tools::is_browser_member(&call.name);
            if !browser_call || failed {
                self.propose(call);
            }
            let outcome = if failed {
                ToolOutcome::not_executed(call)
            } else if call.name == "ask_human" && call.toolset.is_none() {
                self.ask_human(call).await
            } else if browser_call {
                let report = exec.run_batch(std::slice::from_ref(call)).await;
                // The executor asks for approvals itself, so the proposal is logged afterwards,
                // once it is known whether the call entered a password.
                if report
                    .approvals
                    .iter()
                    .any(|a| a.reason.contains("(credentials)"))
                    && let Some(v) = entered_value(call)
                {
                    self.redactor.add_secret(&v);
                    if let Some(trace) = &self.deps.trace {
                        trace.add_secret(&v);
                    }
                }
                self.propose(call);
                for a in &report.approvals {
                    self.emit(TaskEvent::ApprovalRequested {
                        step: self.step,
                        call_id: a.call_id.clone(),
                        reason: a.reason.clone(),
                        risk: a.risk,
                    });
                    self.emit(TaskEvent::ApprovalResolved {
                        step: self.step,
                        call_id: a.call_id.clone(),
                        approved: a.approved,
                    });
                }
                if let Some(detail) = report.crashed {
                    return Err(FailureKind::BrowserCrashed { detail });
                }
                report.outcomes.into_iter().next().unwrap_or_else(|| {
                    ToolOutcome::error(call, "Error: the call produced no result.")
                })
            } else {
                ToolOutcome::error(
                    call,
                    format!("Error: there is no tool named `{}`.", call.name),
                )
            };
            failed |= outcome.is_error;
            self.emit(TaskEvent::ActionExecuted {
                step: self.step,
                call_id: call.id.clone(),
                is_error: outcome.is_error,
                summary: summary_of(&outcome),
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            });
            let text = outcome.joined_text();
            if !text.is_empty() {
                self.remember(format!("{} → {}", call.name, text));
            }
            outcomes.push(outcome);
        }
        Ok(outcomes)
    }

    fn propose(&mut self, call: &ToolCall) {
        self.emit(TaskEvent::ActionProposed {
            step: self.step,
            call_id: call.id.clone(),
            name: call.name.clone(),
            input: call.input.clone(),
        });
    }

    async fn ask_human(&mut self, call: &ToolCall) -> ToolOutcome {
        let Some(human) = self.deps.human.clone() else {
            return ToolOutcome::error(
                call,
                "Error: no user is available to answer. Continue without the answer.",
            );
        };
        let Some(question) = call.input["question"]
            .as_str()
            .filter(|q| !q.trim().is_empty())
        else {
            return ToolOutcome::error(call, "Error: ask_human needs a `question`.");
        };
        match human.ask(question).await {
            Some(answer) => ToolOutcome::text(call, answer),
            None => ToolOutcome::error(
                call,
                "Error: the user did not answer. Continue without the answer.",
            ),
        }
    }

    /// Detects the same action on the same page several times in a row.
    fn loop_hint(&mut self, url: &str, calls: &[ToolCall]) -> Option<String> {
        let sig = calls
            .iter()
            .map(|c| format!("{}:{}", c.name, c.input))
            .collect::<Vec<_>>()
            .join(";");
        self.recent.push_back(format!("{url}|{sig}"));
        while self.recent.len() > LOOP_THRESHOLD {
            self.recent.pop_front();
        }
        let repeating = self.recent.len() == LOOP_THRESHOLD
            && self.recent.iter().all(|s| Some(s) == self.recent.front());
        if repeating {
            self.recent.clear();
            Some(format!(
                "You have made the same call {LOOP_THRESHOLD} times on this page without progress. \
                 Read the page again and try a different approach, or explain in your answer why the task cannot be done."
            ))
        } else {
            None
        }
    }
}

/// Runs one task to the end.
pub async fn run_task(spec: &TaskSpec, exec: &mut dyn Executor, deps: &AgentDeps) -> TaskResult {
    let task_id = TaskId::new();
    run_task_with_id(task_id, spec, exec, deps).await
}

/// Like [`run_task`], with a given task id (the trace folder is named after it).
pub async fn run_task_with_id(
    task_id: TaskId,
    spec: &TaskSpec,
    exec: &mut dyn Executor,
    deps: &AgentDeps,
) -> TaskResult {
    let mut run = Run {
        task_id,
        deps,
        seq: 0,
        usage: Usage::default(),
        step: 0,
        recent: VecDeque::new(),
        observations: VecDeque::new(),
        redactor: Redactor::default(),
    };
    run.emit(TaskEvent::TaskStarted { spec: spec.clone() });
    let started = Instant::now();

    let (status, answer, session) = drive(&mut run, spec, exec, started).await;

    if let (Some(trace), Some(session)) = (&deps.trace, &session) {
        trace.write_transcript(&session.transcript());
    }
    run.emit(TaskEvent::TaskFinished {
        status: status.clone(),
        answer: answer.clone(),
        steps: run.step,
        cost_usd: run.usage.cost_usd,
    });
    TaskResult {
        task_id,
        status,
        answer,
        steps: run.step,
        usage: run.usage,
    }
}

/// Resolves when the task is cancelled; never without a control handle.
async fn cancelled(control: Option<&TaskControl>) {
    match control {
        Some(c) => c.cancelled().await,
        None => std::future::pending().await,
    }
}

fn failed(reason: FailureKind) -> TaskStatus {
    TaskStatus::Failed { reason }
}

async fn drive(
    run: &mut Run<'_>,
    spec: &TaskSpec,
    exec: &mut dyn Executor,
    mut started: Instant,
) -> (TaskStatus, Option<String>, Option<Box<dyn LlmSession>>) {
    let limits = &spec.limits;

    // The start page is opened by the harness, not by the model.
    let mut start_error = None;
    if let Some(url) = &spec.start_url {
        let call = ToolCall {
            id: "rp_start".into(),
            name: "navigate".into(),
            input: json!({ "url": url }),
            toolset: Some("browser".into()),
        };
        let report = exec.run_batch(std::slice::from_ref(&call)).await;
        if let Some(detail) = report.crashed {
            return (failed(FailureKind::BrowserCrashed { detail }), None, None);
        }
        if let Some(o) = report.outcomes.first().filter(|o| o.is_error) {
            start_error = Some(o.joined_text());
        }
    }

    let setup = match (
        prompt::system_prompt(run.deps.human.is_some()),
        prompt::task_prompt(
            &spec.prompt,
            spec.start_url.as_deref(),
            start_error.as_deref(),
            limits.max_steps,
        ),
    ) {
        (Ok(system), Ok(task)) => SessionSetup {
            system,
            task,
            tools: if run.deps.human.is_some() {
                vec![tools::ask_human()]
            } else {
                vec![]
            },
            settings: run.deps.actor.clone(),
        },
        (Err(e), _) | (_, Err(e)) => {
            return (
                failed(FailureKind::LlmError {
                    detail: e.to_string(),
                }),
                None,
                None,
            );
        }
    };
    let mut session = match run.deps.llm.start(setup) {
        Ok(s) => s,
        Err(e) => {
            return (
                failed(FailureKind::LlmError {
                    detail: e.to_string(),
                }),
                None,
                None,
            );
        }
    };

    let mut judge_retries = 0;
    let mut answer = None;
    while run.step < limits.max_steps {
        if let Some(control) = run.deps.control.clone() {
            let next = run.step + 1;
            if control.state() == ControlState::Pause {
                run.emit(TaskEvent::Paused { step: next });
                let paused_at = Instant::now();
                let state = control.wait_while_paused().await;
                // Time spent paused does not count against the time budget.
                started += paused_at.elapsed();
                if state != ControlState::Cancel {
                    run.emit(TaskEvent::Resumed { step: next });
                }
            }
            if control.state() == ControlState::Cancel {
                return (failed(FailureKind::Cancelled), answer, Some(session));
            }
        }
        let Some(left) = limits.max_duration.checked_sub(started.elapsed()) else {
            return (
                failed(FailureKind::TimeBudgetExceeded),
                answer,
                Some(session),
            );
        };
        run.step += 1;
        let step = run.step;
        run.emit(TaskEvent::StepStarted { step });

        let next_turn = tokio::time::timeout(left, session.next_turn());
        let turn = tokio::select! {
            t = next_turn => t,
            () = cancelled(run.deps.control.as_deref()) => {
                return (failed(FailureKind::Cancelled), answer, Some(session));
            }
        };
        let turn = match turn {
            Err(_) => {
                return (
                    failed(FailureKind::TimeBudgetExceeded),
                    answer,
                    Some(session),
                );
            }
            Ok(Err(e)) => {
                return (
                    failed(FailureKind::LlmError {
                        detail: e.to_string(),
                    }),
                    answer,
                    Some(session),
                );
            }
            Ok(Ok(t)) => t,
        };
        run.usage.add(&turn.usage);
        run.emit(TaskEvent::LlmUsage {
            step,
            input: turn.usage.input_tokens,
            cache_read: turn.usage.cache_read_tokens,
            cache_write: turn.usage.cache_write_tokens,
            output: turn.usage.output_tokens,
            cost_usd: turn.usage.cost_usd,
        });
        for t in turn
            .thinking
            .iter()
            .chain(std::iter::once(&turn.text))
            .filter(|t| !t.trim().is_empty())
        {
            run.emit(TaskEvent::Thought {
                step,
                text: t.clone(),
            });
        }
        if turn.fell_back {
            run.emit(TaskEvent::SystemHint {
                step,
                text: format!(
                    "The request was declined and answered by the fallback model {}.",
                    turn.model
                ),
            });
        }
        if run.usage.cost_usd > limits.max_cost_usd {
            return (
                failed(FailureKind::CostBudgetExceeded),
                answer,
                Some(session),
            );
        }

        match turn.stop {
            StopReason::ToolUse if !turn.tool_calls.is_empty() => {
                let outcomes = match run.run_calls(exec, &turn.tool_calls).await {
                    Ok(o) => o,
                    Err(kind) => return (failed(kind), answer, Some(session)),
                };
                session.push_tool_results(&outcomes);
                let (url, title) = exec.page().await.unwrap_or_default();
                let shot = match (&run.deps.trace, exec.screenshot().await) {
                    (Some(trace), Some(jpeg)) => trace.save_screenshot(step, &jpeg),
                    _ => None,
                };
                run.emit(TaskEvent::Observation {
                    step,
                    url: url.clone(),
                    title,
                    screenshot: shot,
                });
                if let Some(hint) = run.loop_hint(&url, &turn.tool_calls) {
                    run.emit(TaskEvent::SystemHint {
                        step,
                        text: hint.clone(),
                    });
                    session.push_system(&hint);
                }
            }
            StopReason::PauseTurn => {}
            StopReason::EndTurn | StopReason::ToolUse => {
                let text = turn.text.trim().to_owned();
                answer = Some(text.clone());
                let (url, title) = exec.page().await.unwrap_or_default();
                let evidence = Evidence {
                    url,
                    title,
                    observations: run.evidence_text(),
                };
                match run.deps.judge.judge(&spec.prompt, &text, &evidence).await {
                    Ok((verdict, usage)) => {
                        run.usage.add(&usage);
                        match verdict {
                            Verdict::Pass => {
                                run.emit(TaskEvent::Evaluation {
                                    passed: true,
                                    feedback: String::new(),
                                });
                                return (TaskStatus::Succeeded, answer, Some(session));
                            }
                            Verdict::Fail(feedback) => {
                                run.emit(TaskEvent::Evaluation {
                                    passed: false,
                                    feedback: feedback.clone(),
                                });
                                if judge_retries >= JUDGE_RETRIES {
                                    return (
                                        failed(FailureKind::JudgeRejected { feedback }),
                                        answer,
                                        Some(session),
                                    );
                                }
                                judge_retries += 1;
                                let note = format!(
                                    "A check of your answer found a problem: {feedback} Continue the task and give a corrected answer."
                                );
                                run.emit(TaskEvent::SystemHint {
                                    step,
                                    text: note.clone(),
                                });
                                session.push_system(&note);
                            }
                        }
                    }
                    Err(e) => {
                        return (
                            failed(FailureKind::LlmError {
                                detail: format!("judge: {e}"),
                            }),
                            answer,
                            Some(session),
                        );
                    }
                }
            }
            StopReason::MaxTokens => {
                let note =
                    "Your last reply was cut off at the output limit. Continue with shorter steps.";
                run.emit(TaskEvent::SystemHint {
                    step,
                    text: note.into(),
                });
                if turn.tool_calls.is_empty() {
                    session.push_user(note);
                } else {
                    // Every tool_use needs a result, even one cut off before it ran.
                    let cut: Vec<ToolOutcome> = turn
                        .tool_calls
                        .iter()
                        .map(|c| {
                            ToolOutcome::error(
                                c,
                                "Error: this call was cut off at the output limit and did not run.",
                            )
                        })
                        .collect();
                    session.push_tool_results(&cut);
                    session.push_system(note);
                }
            }
            StopReason::Refusal => return (failed(FailureKind::Refused), answer, Some(session)),
            StopReason::Other => {
                return (
                    failed(FailureKind::LlmError {
                        detail: "the model stopped for an unknown reason".into(),
                    }),
                    answer,
                    Some(session),
                );
            }
        }
    }
    (
        failed(FailureKind::StepBudgetExceeded),
        answer,
        Some(session),
    )
}
