//! REST and WebSocket message types shared by the server and the WASM frontend.
//!
//! Everything here compiles for `wasm32-unknown-unknown`: the web UI uses the same types as
//! the server, so a change on one side that the other misses fails to compile.

mod api;
mod steps;
mod ws;

pub use api::{
    ActionView, ApprovalDecision, CreateTask, EventPage, Health, PendingApproval, StepView,
    TaskDetail, TaskList, TaskState, TaskSummary,
};
pub use rp_core::{EventEnvelope, FailureKind, RiskLevel, TaskEvent, TaskId, TaskSpec, TaskStatus};
pub use steps::apply_event;
pub use ws::{ClientMsg, ControlAction, Highlight, ServerMsg, decode_frame, encode_frame};

/// Prefix of every REST route.
pub const API_PREFIX: &str = "/api/v1";
