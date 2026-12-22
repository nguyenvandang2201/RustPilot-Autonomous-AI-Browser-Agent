//! Domain types and ports (traits) shared by every RustPilot crate.
//!
//! This crate does no I/O and does not depend on tokio or on the CDP client, so the
//! perception, policy and agent logic built on it can be tested without a browser.

pub mod action;
pub mod event;
pub mod ids;
pub mod input;
pub mod outcome;
pub mod plan;
pub mod ports;
pub mod task;

pub use action::{BrowserAction, Invocation, ParseError, ReadFilter, ScrollDirection, Target};
pub use event::{EventEnvelope, TaskEvent};
pub use ids::TaskId;
pub use input::{PointerButton, UserInput};
pub use outcome::{BrowserState, ContentBlock, StateChange, TabEntry, ToolCall, ToolOutcome};
pub use plan::{Plan, PlanStatus, PlanStep};
pub use ports::{
    ActionContext, ApprovalAnswer, ApprovalRequest, Approver, Decision, ElementInfo, FormInfo,
    Guards, Human, Policy, Revealed, RiskLevel, Secrets, SemanticFind,
};
pub use task::{FailureKind, Limits, TaskSpec, TaskStatus};
