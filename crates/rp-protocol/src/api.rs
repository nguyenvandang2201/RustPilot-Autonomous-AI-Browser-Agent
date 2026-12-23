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
    /// Waiting for the user to approve or reject an action.
    AwaitingApproval,
    /// Waiting for the user to resume it.
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

impl TaskState {
    pub const ALL: [Self; 7] = [
        Self::Queued,
        Self::Running,
        Self::AwaitingApproval,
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
            Self::AwaitingApproval => "awaiting_approval",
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

/// What a task does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// One agent with one browser.
    #[default]
    Agent,
    /// A research lead: plans, runs researchers as sub-tasks and writes a cited report.
    Research,
}

impl TaskKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Research => "research",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Agent, Self::Research]
            .into_iter()
            .find(|k| k.as_str() == s)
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
    /// `research`: the prompt is a question, answered by a report with citations.
    #[serde(default)]
    pub mode: Option<TaskKind>,
    /// Research only: how many researchers run at once (1–8, 4 by default).
    #[serde(default)]
    pub researchers: Option<u32>,
}

/// One task in a list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaskSummary {
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub id: TaskId,
    /// The task that started this one (research sub-tasks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub parent_id: Option<TaskId>,
    #[serde(default)]
    pub kind: TaskKind,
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
    /// The text the action would type, which the user may change before approving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Whether `GET /tasks/{id}/approvals/{approval_id}/screenshot` has the page with the
    /// element outlined.
    #[serde(default)]
    pub screenshot: bool,
    /// Milliseconds since the Unix epoch.
    #[serde(default)]
    pub created_ms: u64,
    /// When the approval is rejected if nobody answers, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub expires_ms: u64,
}

/// `POST /tasks/{id}/approvals/{approval_id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApprovalDecision {
    pub approve: bool,
    /// Replaces the text the action would type (approvals with a `value` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Passed to the agent with the decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One entry of `GET /approvals`: every approval waiting, across tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct InboxItem {
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub task_id: TaskId,
    pub prompt: String,
    pub approval: PendingApproval,
}

/// What a user may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Reads tasks, events and pictures.
    Viewer,
    /// Also creates and controls tasks, answers approvals and takes over the browser.
    Operator,
    /// Also manages users, tokens and the audit log.
    Admin,
}

impl Role {
    pub const ALL: [Self; 3] = [Self::Viewer, Self::Operator, Self::Admin];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Operator => "operator",
            Self::Admin => "admin",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// Whether this role includes everything `other` may do.
    #[must_use]
    pub fn allows(self, other: Self) -> bool {
        self >= other
    }
}

/// `POST /auth/login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub username: String,
    pub password: String,
}

/// `GET /auth/me`, and the answer to a login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Me {
    pub username: String,
    pub role: Role,
    /// Send back as `X-CSRF-Token` with every change made with the session cookie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csrf_token: Option<String>,
}

/// `POST /tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateToken {
    pub name: String,
    /// At most the role of the user who creates it; that role by default.
    #[serde(default)]
    pub role: Option<Role>,
}

/// An API token. The secret is shown once, when the token is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TokenInfo {
    pub id: String,
    pub name: String,
    pub username: String,
    pub role: Role,
    pub created_ms: u64,
    pub last_used_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// One line of the audit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuditEntry {
    pub id: i64,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: u64,
    /// Who did it: a username, `token:<name>`, `agent` or `system`.
    pub actor: String,
    /// What was done, e.g. `approval.approved`, `task.created`, `login.failed`.
    pub action: String,
    pub task_id: Option<String>,
    pub detail: String,
}

/// `GET /audit`: newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuditPage {
    pub entries: Vec<AuditEntry>,
    /// Pass as `before` for older entries; `None` on the last page.
    pub next_before: Option<i64>,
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

/// One fact a researcher recorded, with the quote that supports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FindingView {
    /// Number in the task, from 1.
    pub n: u32,
    pub claim: String,
    pub evidence_quote: String,
    pub source_url: String,
    #[serde(default)]
    pub source_title: String,
    /// Seconds since the Unix epoch.
    pub retrieved_at: u64,
    pub confidence: f64,
    #[serde(default)]
    pub subquestion: String,
    /// The researcher that recorded it, e.g. `researcher-2`.
    #[serde(default)]
    pub agent: String,
}

/// `GET /tasks/{id}/findings`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FindingList {
    pub findings: Vec<FindingView>,
}

/// `GET /tasks/{id}/children`: oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ChildList {
    pub tasks: Vec<TaskSummary>,
}

/// Formats of `GET /tasks/{id}/report/{format}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReportFormat {
    Md,
    Json,
    Csv,
}

impl ReportFormat {
    pub const ALL: [Self; 3] = [Self::Md, Self::Json, Self::Csv];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Md => "md",
            Self::Json => "json",
            Self::Csv => "csv",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }

    #[must_use]
    pub fn mime(self) -> &'static str {
        match self {
            Self::Md => "text/markdown; charset=utf-8",
            Self::Json => "application/json",
            Self::Csv => "text/csv; charset=utf-8",
        }
    }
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
