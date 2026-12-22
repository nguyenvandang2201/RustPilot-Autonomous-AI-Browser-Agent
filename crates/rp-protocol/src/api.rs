//! REST bodies.

use rp_core::{EventEnvelope, FailureKind, RiskLevel, TaskId, TaskSpec, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where a task is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Waiting for a free slot.
    Queued,
    Running,
    /// Waiting for the user to resume it.
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

impl TaskState {
    pub const ALL: [Self; 6] = [
        Self::Queued,
        Self::Running,
        Self::Paused,
        Self::Succeeded,
        Self::Failed,
        Self::Cancelled,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s)
    }

    /// Whether the task can still change.
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    /// The state that ends a run with this status.
    #[must_use]
    pub fn of(status: &TaskStatus) -> Self {
        match status {
            TaskStatus::Running => Self::Running,
            TaskStatus::Succeeded => Self::Succeeded,
            TaskStatus::Failed {
                reason: FailureKind::Cancelled,
            } => Self::Cancelled,
            TaskStatus::Failed { .. } => Self::Failed,
        }
    }
}

/// `POST /tasks`. Missing limits come from the server's policy profile.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateTask {
    pub prompt: String,
    #[serde(default)]
    pub start_url: Option<String>,
    #[serde(default)]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub max_duration_secs: Option<u64>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub model_profile: Option<String>,
    #[serde(default)]
    pub policy_profile: Option<String>,
}

/// One task in a list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskSummary {
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub id: TaskId,
    pub prompt: String,
    pub state: TaskState,
    /// Milliseconds since the Unix epoch.
    pub created_ms: u64,
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    pub steps: u32,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
    pub answer: Option<String>,
    #[cfg_attr(feature = "openapi", schema(value_type = Option<Object>))]
    pub failure: Option<FailureKind>,
}

/// `GET /tasks`: newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskList {
    pub tasks: Vec<TaskSummary>,
    /// Pass as `cursor` for the next page; `None` on the last page.
    pub next_cursor: Option<String>,
}

/// An approval the agent is waiting for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PendingApproval {
    pub id: String,
    /// The action, e.g. `left_click on "Đặt hàng"`.
    pub summary: String,
    pub reason: String,
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub risk: RiskLevel,
    pub page_url: String,
}

/// `POST /tasks/{id}/approvals/{approval_id}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApprovalDecision {
    pub approve: bool,
}

/// `GET /tasks/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskDetail {
    #[serde(flatten)]
    pub summary: TaskSummary,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub spec: TaskSpec,
    pub pending_approvals: Vec<PendingApproval>,
    /// Sequence number of the last stored event.
    pub last_seq: u64,
}

/// One call of a step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ActionView {
    pub call_id: String,
    pub name: String,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub input: Value,
    /// `None` until the call has run.
    pub is_error: Option<bool>,
    pub summary: Option<String>,
    pub duration_ms: Option<u64>,
    /// `Some(approved)` when the user was asked.
    pub approved: Option<bool>,
}

/// One step of a task, built from its events by [`apply_event`](crate::apply_event).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct StepView {
    pub step: u32,
    pub started_ms: u64,
    /// From the step's start to its observation.
    pub duration_ms: Option<u64>,
    pub url: Option<String>,
    pub title: Option<String>,
    pub thoughts: Vec<String>,
    pub actions: Vec<ActionView>,
    pub notes: Vec<String>,
    /// Whether `GET /tasks/{id}/steps/{step}/screenshot` has a picture.
    pub screenshot: bool,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
}

/// `GET /tasks/{id}/events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EventPage {
    #[cfg_attr(feature = "openapi", schema(value_type = Vec<Object>))]
    pub events: Vec<EventEnvelope>,
    /// Pass as `after_seq` for more; `None` when there is nothing after this page.
    pub next_after_seq: Option<u64>,
}

/// `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Health {
    pub status: String,
    pub version: String,
    pub running: usize,
    pub queued: usize,
}
