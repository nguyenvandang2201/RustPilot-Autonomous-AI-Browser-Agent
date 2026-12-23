//! The agent loop: model turns, tool calls with policy and approvals, budgets, planning,
//! recovery, loop detection, context management, the evaluator, and the trace of each run.

pub mod agent;
pub mod checkpoint;
pub mod context;
pub mod control;
pub mod evaluator;
pub mod executor;
pub mod find;
pub mod loop_detect;
pub mod planner;
pub mod prompt;
pub mod recovery;
pub mod setup;
pub mod toolbox;
pub mod trace;

/// The evaluator under its earlier name.
pub use evaluator as judge;

pub use agent::{
    AgentDeps, AgentOptions, RunStats, TaskResult, resume_task, run_task, run_task_after,
    run_task_with_id,
};
pub use checkpoint::{CHECKPOINT_VERSION, Checkpoint, Checkpointer};
pub use control::{ControlState, TaskControl};
pub use evaluator::{AcceptAll, Evidence, Judge, LlmJudge, Verdict};
pub use executor::Executor;
pub use find::LlmFinder;
pub use recovery::RetryPolicy;
pub use toolbox::{AgentTool, ToolContext, ToolReply};
pub use trace::{EventSink, Redactor, TraceWriter};
