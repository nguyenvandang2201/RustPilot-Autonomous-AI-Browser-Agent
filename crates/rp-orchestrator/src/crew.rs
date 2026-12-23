//! Sub-agents: tasks a task starts, each with its own browser context and a share of its
//! parent's budget, run under the [`Supervisor`] as children of the parent.
//!
//! What a sub-agent inherits and cannot change: the parent's browser policy (its browser is
//! opened by the same [`BrowserLeaser`], with the same session options), the parent's
//! model settings and judge, and a budget that comes out of the parent's. It never gets
//! `ask_human`. Cancelling the parent cancels it, and its browser context is given back when
//! it ends, however it ends.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rp_agent::{AgentDeps, AgentOptions, AgentTool, EventSink, Executor, Judge, TaskResult};
use rp_browser::{BrowserPool, SessionOptions};
use rp_core::{Limits, TaskId, TaskSpec, TaskStatus};
use rp_llm::{LlmProvider, ModelSettings};

use crate::budget::{Allowance, Budget, BudgetError};
use crate::polite::{PoliteExecutor, Politeness};
use crate::supervisor::{JobEnd, JobSpec, Supervisor};

/// Opens a browser context for an agent. Dropping the browser gives the context back.
#[async_trait]
pub trait BrowserLeaser: Send + Sync {
    async fn lease(&self) -> Result<Box<dyn Executor>, String>;
}

/// Contexts from a [`BrowserPool`], all with the session options of the owner of the crew.
pub struct PoolLeaser {
    pub pool: BrowserPool,
    pub options: Arc<dyn Fn() -> SessionOptions + Send + Sync>,
}

#[async_trait]
impl BrowserLeaser for PoolLeaser {
    async fn lease(&self) -> Result<Box<dyn Executor>, String> {
        self.pool
            .lease((self.options)())
            .await
            .map(|l| Box::new(l) as Box<dyn Executor>)
            .map_err(|e| e.to_string())
    }
}

/// What a supervised job returns.
#[derive(Debug, Clone)]
pub enum JobOutput {
    Agent(Box<ChildEnd>),
    Research(Box<crate::research::ResearchOutcome>),
}

/// A sub-agent as the UI sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildInfo {
    pub id: TaskId,
    pub parent: TaskId,
    pub label: String,
    pub goal: String,
    pub depth: u32,
}

/// Told about sub-agents as they start and end (progress in the UI, stored rows).
#[async_trait]
pub trait CrewObserver: Send + Sync {
    /// A sub-agent is about to wait for its browser; returns where its events go. Its
    /// first event is sent after this returns.
    async fn child_started(&self, child: &ChildInfo, spec: &TaskSpec) -> Vec<Arc<dyn EventSink>> {
        let _ = (child, spec);
        Vec::new()
    }
    /// Called once for every sub-agent `child_started` was called for, however it ended.
    async fn child_finished(&self, child: &ChildInfo, end: &ChildEnd) {
        let _ = (child, end);
    }
}

/// One sub-task to run.
pub struct ChildTask {
    /// Short name for the UI and logs, such as `researcher-2`.
    pub label: String,
    pub goal: String,
    pub start_url: Option<String>,
    /// Tools besides the browser (for example `record_finding`).
    pub tools: Vec<Arc<dyn AgentTool>>,
    /// Role instructions added to its first message.
    pub instructions: Option<String>,
    /// Whether it may start sub-agents of its own (still limited by the depth of the tree).
    pub may_spawn: bool,
}

/// How a sub-task ended, with the pages its browser visited (to check citations against).
#[derive(Debug, Clone)]
pub struct ChildEnd {
    pub id: TaskId,
    pub label: String,
    /// `None` when it did not run to the end (cancelled, no browser, no budget).
    pub result: Option<TaskResult>,
    pub error: Option<String>,
    pub visited: Vec<String>,
    /// The share of the parent's budget it had.
    pub share: Allowance,
}

impl ChildEnd {
    #[must_use]
    pub fn cost_usd(&self) -> f64 {
        self.result.as_ref().map_or(0.0, |r| r.usage.cost_usd)
    }

    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.result
            .as_ref()
            .is_some_and(|r| r.status == TaskStatus::Succeeded)
    }
}

/// Everything sub-agents are made from. Cloned into every sub-agent (cheap: all shared).
#[derive(Clone)]
pub struct Crew {
    pub supervisor: Supervisor<JobOutput>,
    pub browsers: Arc<dyn BrowserLeaser>,
    pub llm: Arc<dyn LlmProvider>,
    pub actor: ModelSettings,
    pub judge: Arc<dyn Judge>,
    /// The base options of a sub-agent (planner, context policy, retries); tools and
    /// instructions come from the [`ChildTask`].
    pub options: AgentOptions,
    pub polite: Option<Arc<Politeness>>,
    pub observer: Option<Arc<dyn CrewObserver>>,
    pub user: String,
    pub policy_profile: String,
    pub model_profile: String,
    /// The most sub-agents one call starts.
    pub max_fanout: usize,
    /// The most a single sub-agent gets, however much the parent has left.
    pub child_cap: Allowance,
    pub child_max_duration: Duration,
}

/// The most sub-agents one fan-out may start, whatever the configuration says.
pub const HARD_MAX_FANOUT: usize = 8;

impl Crew {
    /// Runs the tasks as children of `parent` at once and waits for all of them.
    ///
    /// The budget left (after `cost_left_usd`, what the parent's own run may still spend,
    /// when it is known) is split evenly; each child reserves its share before it starts.
    /// Tasks past [`Self::max_fanout`] are not run and come back with an error.
    pub async fn run_children(
        &self,
        parent: TaskId,
        budget: &Budget,
        cost_left_usd: Option<f64>,
        tasks: Vec<ChildTask>,
    ) -> Result<Vec<ChildEnd>, BudgetError> {
        if !budget.can_spawn() {
            return Err(BudgetError::TooDeep {
                max: budget.depth(),
            });
        }
        let max = self.max_fanout.clamp(1, HARD_MAX_FANOUT);
        let n = tasks.len().min(max);
        let mut share = budget.share_of(n, self.child_cap);
        if let Some(left) = cost_left_usd {
            share.cost_usd = share.cost_usd.min(left / n.max(1) as f64);
        }

        let mut ends: Vec<Option<ChildEnd>> = Vec::new();
        let mut waits = Vec::new();
        for (i, task) in tasks.into_iter().enumerate() {
            let id = TaskId::new();
            if i >= max {
                ends.push(Some(ChildEnd {
                    id,
                    label: task.label,
                    result: None,
                    error: Some(format!("not started: at most {max} sub-agents at once")),
                    visited: Vec::new(),
                    share: Allowance {
                        cost_usd: 0.0,
                        steps: 0,
                    },
                }));
                continue;
            }
            let reservation = match budget.reserve(share) {
                Ok(r) => r,
                Err(e) => {
                    ends.push(Some(ChildEnd {
                        id,
                        label: task.label,
                        result: None,
                        error: Some(format!("not started: {e}")),
                        visited: Vec::new(),
                        share: Allowance {
                            cost_usd: 0.0,
                            steps: 0,
                        },
                    }));
                    continue;
                }
            };
            let info = ChildInfo {
                id,
                parent,
                label: task.label.clone(),
                goal: task.goal.clone(),
                depth: budget.depth() + 1,
            };
            let crew = self.clone();
            let spec = JobSpec {
                id,
                ..JobSpec::child_of(parent, &self.user, &task.label)
            };
            let label = task.label.clone();
            let got = reservation.share();
            let submitted = self.supervisor.submit(spec, move |ctx| async move {
                let end = crew
                    .run_one(ctx.control, info.clone(), task, reservation)
                    .await;
                if let Some(o) = &crew.observer {
                    o.child_finished(&info, &end).await;
                }
                JobOutput::Agent(Box::new(end))
            });
            match submitted {
                Ok(handle) => {
                    ends.push(None);
                    waits.push((ends.len() - 1, id, label, got, handle));
                }
                Err(e) => ends.push(Some(ChildEnd {
                    id,
                    label,
                    result: None,
                    error: Some(format!("not started: {e}")),
                    visited: Vec::new(),
                    share: got,
                })),
            }
        }

        let finished = futures::future::join_all(waits.into_iter().map(
            |(slot, id, label, share, handle)| async move {
                let end = match handle.wait().await {
                    JobEnd::Finished(JobOutput::Agent(end)) => *end,
                    JobEnd::Finished(JobOutput::Research(_)) => ChildEnd {
                        id,
                        label,
                        result: None,
                        error: Some("unexpected research result".into()),
                        visited: Vec::new(),
                        share,
                    },
                    JobEnd::Cancelled => ChildEnd {
                        id,
                        label,
                        result: None,
                        error: Some("cancelled".into()),
                        visited: Vec::new(),
                        share,
                    },
                    JobEnd::Panicked(why) => ChildEnd {
                        id,
                        label,
                        result: None,
                        error: Some(why),
                        visited: Vec::new(),
                        share,
                    },
                };
                (slot, end)
            },
        ))
        .await;
        for (slot, end) in finished {
            ends[slot] = Some(end);
        }
        Ok(ends.into_iter().flatten().collect())
    }

    async fn run_one(
        &self,
        control: Arc<rp_agent::TaskControl>,
        info: ChildInfo,
        task: ChildTask,
        reservation: crate::budget::Reservation,
    ) -> ChildEnd {
        let share = reservation.share();
        let end =
            |result: Option<TaskResult>, error: Option<String>, visited: Vec<String>| ChildEnd {
                id: info.id,
                label: info.label.clone(),
                result,
                error,
                visited,
                share,
            };
        let spec = TaskSpec {
            prompt: task.goal.clone(),
            start_url: task.start_url.clone(),
            limits: Limits {
                max_steps: share.steps,
                max_duration: self.child_max_duration,
                max_cost_usd: share.cost_usd,
            },
            policy_profile: self.policy_profile.clone(),
            model_profile: self.model_profile.clone(),
        };
        let sinks = match &self.observer {
            Some(o) => o.child_started(&info, &spec).await,
            None => Vec::new(),
        };
        // Waiting for a browser ends when the parent is cancelled.
        let leased = tokio::select! {
            l = self.browsers.lease() => l,
            () = control.cancelled() => return end(None, Some("cancelled".into()), Vec::new()),
        };
        let browser = match leased {
            Ok(b) => b,
            Err(e) => return end(None, Some(format!("no browser: {e}")), Vec::new()),
        };
        let mut exec: Box<dyn Executor> = match &self.polite {
            Some(p) => Box::new(PoliteExecutor::new(browser, Arc::clone(p))),
            None => browser,
        };

        let mut tools = task.tools;
        if task.may_spawn && reservation.budget.can_spawn() {
            tools.push(Arc::new(crate::subagent::SpawnSubagent::new(
                self.clone(),
                info.id,
                reservation.budget.clone(),
            )));
        }
        let mut options = self.options.clone();
        options.tools = tools;
        options.instructions = task.instructions;
        let deps = AgentDeps {
            llm: Arc::clone(&self.llm),
            actor: self.actor.clone(),
            judge: Arc::clone(&self.judge),
            human: None,
            sinks,
            trace: None,
            control: Some(Arc::clone(&control)),
            options,
        };
        let result = rp_agent::run_task_with_id(info.id, &spec, &mut exec, &deps).await;
        let visited = exec.visited().await;
        drop(exec);
        reservation
            .budget
            .charge(result.usage.cost_usd, result.steps);
        reservation.settle();
        let error = match &result.status {
            TaskStatus::Failed { reason } => Some(format!("{reason:?}")),
            _ => None,
        };
        end(Some(result), error, visited)
    }
}
