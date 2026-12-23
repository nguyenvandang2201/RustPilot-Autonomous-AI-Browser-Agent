//! REST and WebSocket message types shared by the server and the WASM frontend.
//!
//! Everything here compiles for `wasm32-unknown-unknown`: the web UI uses the same types as
//! the server, so a change on one side that the other misses fails to compile.

mod api;
mod steps;
mod ws;

pub use api::{
    ActionView, ApprovalDecision, AuditEntry, AuditPage, ChildList, CreateTask, CreateToken,
    EventPage, FindingList, FindingView, Health, InboxItem, Login, Me, PendingApproval,
    ReportFormat, Role, StepView, TaskDetail, TaskKind, TaskList, TaskState, TaskSummary,
    TokenInfo,
};
pub use rp_core::{
    EventEnvelope, FailureKind, PointerButton, RiskLevel, TaskEvent, TaskId, TaskSpec, TaskStatus,
    UserInput,
};
pub use steps::apply_event;
pub use ws::{ClientMsg, ControlAction, Highlight, ServerMsg, decode_frame, encode_frame};

/// Prefix of every REST route.
pub const API_PREFIX: &str = "/api/v1";

/// The session cookie.
pub const SESSION_COOKIE: &str = "rp_session";

/// The header that carries the CSRF token with changes made with the session cookie.
pub const CSRF_HEADER: &str = "x-csrf-token";
