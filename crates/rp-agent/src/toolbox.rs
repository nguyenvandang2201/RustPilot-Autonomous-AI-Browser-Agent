//! Tools that other crates add to a run (`spawn_subagent`, `extract_structured`, …).

use std::sync::Arc;

use async_trait::async_trait;
use rp_core::TaskId;
use rp_llm::{CustomTool, Usage};
use serde_json::Value;

use crate::control::TaskControl;
use crate::executor::Executor;

/// What a tool call can use.
pub struct ToolContext<'a> {
    pub task_id: TaskId,
    pub step: u32,
    /// The browser of the run (to read the page, or to check where it has been).
    pub exec: &'a mut dyn Executor,
    pub control: Option<Arc<TaskControl>>,
    /// What the run may still spend, after this turn's model call.
    pub cost_left_usd: f64,
    pub steps_left: u32,
}

/// The result of a tool call.
#[derive(Debug, Clone, Default)]
pub struct ToolReply {
    pub text: String,
    pub is_error: bool,
    /// Model usage of the tool (a sub-agent, an extraction call), added to the run's.
    pub usage: Usage,
}

impl ToolReply {
    #[must_use]
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_usage(mut self, usage: Usage) -> Self {
        self.usage = usage;
        self
    }
}

/// A tool besides the browser toolset and the built-in ones.
#[async_trait]
pub trait AgentTool: Send + Sync {
    /// Its name, description and input schema, as the model sees them. Must not change
    /// during a run (prompt caching).
    fn spec(&self) -> CustomTool;
    async fn call(&self, ctx: ToolContext<'_>, input: &Value) -> ToolReply;
}
