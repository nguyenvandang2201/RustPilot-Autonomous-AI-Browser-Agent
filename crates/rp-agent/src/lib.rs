//! The agent loop: model turns, tool calls with policy and approvals, budgets, the judge,
//! and the trace of each run.

pub mod agent;
pub mod control;
pub mod executor;
pub mod judge;
pub mod prompt;
pub mod trace;

pub use agent::{AgentDeps, TaskResult, run_task, run_task_with_id};
pub use control::{ControlState, TaskControl};
pub use executor::Executor;
pub use judge::{AcceptAll, Evidence, Judge, LlmJudge, Verdict};
pub use trace::{EventSink, Redactor, TraceWriter};
