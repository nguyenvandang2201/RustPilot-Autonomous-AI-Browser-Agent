//! Task events: the trace of a run (`runs/<task_id>/events.jsonl`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::TaskId;
use crate::plan::Plan;
use crate::ports::RiskLevel;
use crate::task::{TaskSpec, TaskStatus};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskEvent {
    TaskStarted {
        spec: TaskSpec,
    },
    StepStarted {
        step: u32,
    },
    /// Text the model wrote this turn (progress notes or the final answer draft).
    Thought {
        step: u32,
        text: String,
    },
    ActionProposed {
        step: u32,
        call_id: String,
        name: String,
        input: Value,
    },
    ApprovalRequested {
        step: u32,
        call_id: String,
        reason: String,
        risk: RiskLevel,
    },
    ApprovalResolved {
        step: u32,
        call_id: String,
        approved: bool,
        /// The user changed the value the action enters.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        edited: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Content the agent read looked like instructions aimed at it; the next action that
    /// changes anything needs approval.
    InjectionSuspected {
        step: u32,
        url: String,
        reason: String,
    },
    /// The user took control of the browser (`true`) or gave it back (`false`).
    Takeover {
        step: u32,
        active: bool,
    },
    ActionExecuted {
        step: u32,
        call_id: String,
        is_error: bool,
        /// Result text, cut to a few hundred characters.
        summary: String,
        duration_ms: u64,
    },
    Observation {
        step: u32,
        url: String,
        title: String,
        screenshot: Option<String>,
    },
    LlmUsage {
        step: u32,
        input: u64,
        cache_read: u64,
        cache_write: u64,
        output: u64,
        cost_usd: f64,
    },
    SystemHint {
        step: u32,
        text: String,
    },
    /// The plan was made or changed (by the planner or by the agent's `update_plan`).
    PlanUpdated {
        step: u32,
        plan: Plan,
    },
    /// The user paused the task; it waits before this step.
    Paused {
        step: u32,
    },
    Resumed {
        step: u32,
    },
    Evaluation {
        passed: bool,
        feedback: String,
    },
    TaskFinished {
        status: TaskStatus,
        answer: Option<String>,
        steps: u32,
        cost_usd: f64,
    },
}

/// An event with its position in the task's log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub task_id: TaskId,
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: u64,
    #[serde(flatten)]
    pub event: TaskEvent,
}
