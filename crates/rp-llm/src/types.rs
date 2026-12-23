//! Provider-independent types: turns, usage, errors and the session traits.

use async_trait::async_trait;
use rp_core::{ToolCall, ToolOutcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Why the model stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    ToolUse,
    EndTurn,
    /// A long server-side turn was paused: send the conversation again to continue.
    PauseTurn,
    MaxTokens,
    Refusal,
    Other,
}

/// Token usage of one call and what it cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: f64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.cost_usd += other.cost_usd;
    }
}

/// Prices in USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl Pricing {
    #[must_use]
    pub fn cost(&self, input: u64, output: u64, cache_read: u64, cache_write: u64) -> f64 {
        let m = 1_000_000.0;
        (input as f64 * self.input
            + output as f64 * self.output
            + cache_read as f64 * self.cache_read
            + cache_write as f64 * self.cache_write)
            / m
    }
}

/// One reply of the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantTurn {
    /// The visible text of the reply.
    pub text: String,
    /// Thinking summaries, when the provider returns them.
    #[serde(default)]
    pub thinking: Vec<String>,
    pub tool_calls: Vec<ToolCall>,
    pub stop: StopReason,
    pub usage: Usage,
    /// The model that produced the reply (after a fallback, the fallback model).
    pub model: String,
    /// Whether a server-side fallback happened during this turn.
    #[serde(default)]
    pub fell_back: bool,
    /// Whether the provider compacted the earlier conversation into a summary in this turn.
    #[serde(default)]
    pub compacted: bool,
}

/// Model choice for one role (actor, judge, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSettings {
    pub model: String,
    /// `low`, `medium`, `high`, `xhigh` or `max`; providers without effort ignore it.
    #[serde(default)]
    pub effort: Option<String>,
    pub max_tokens: u32,
}

/// One of RustPilot's own tools (outside the browser toolset), such as `ask_human`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Clearing old tool results once the context grows (`clear_tool_uses_20250919`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearToolUses {
    /// Clear when the prompt reaches this many input tokens.
    pub trigger_tokens: u32,
    /// The most recent tool uses kept intact.
    pub keep_tool_uses: u32,
    /// Only clear when at least this many tokens go (a clear invalidates the prompt cache).
    pub clear_at_least_tokens: u32,
    /// Tools whose uses are never cleared.
    pub exclude_tools: Vec<String>,
}

/// How a long conversation is kept inside the context window. Providers that cannot do this
/// server-side ignore it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContextPolicy {
    pub clear_tool_uses: Option<ClearToolUses>,
    /// Summarize the earlier conversation when the prompt reaches this many tokens.
    pub compact_at_tokens: Option<u32>,
}

/// The model's own web search (`web_search_20260318`, run by the provider). It finds pages;
/// the agent still opens them in its browser to read and cite them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WebSearch {
    /// Searches allowed per model call.
    pub max_uses: u32,
    /// Only results from these domains (when not empty).
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// Never results from these domains (ignored when `allowed_domains` is set).
    #[serde(default)]
    pub blocked_domains: Vec<String>,
}

/// What a new session starts with. Both are frozen for the whole session (prompt caching).
#[derive(Debug, Clone)]
pub struct SessionSetup {
    pub system: String,
    /// The first user message: the task.
    pub task: String,
    pub tools: Vec<CustomTool>,
    pub settings: ModelSettings,
    pub context: ContextPolicy,
    /// Providers without a server-side search ignore it.
    pub web_search: Option<WebSearch>,
}

/// A one-shot request whose answer must follow a JSON schema (used by the judge).
#[derive(Debug, Clone)]
pub struct StructuredRequest {
    pub system: String,
    pub prompt: String,
    pub schema: Value,
    pub settings: ModelSettings,
}

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("no credentials: {0}")]
    Credentials(String),
    #[error("LLM API error: {0}")]
    Api(String),
    /// Rate limits, overload, server errors, timeouts and lost connections: a later retry
    /// may succeed.
    #[error("LLM API temporarily unavailable: {0}")]
    Retryable(String),
    #[error("the LLM reply could not be read: {0}")]
    Decode(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("replay: {0}")]
    Replay(String),
}

impl LlmError {
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Retryable(_))
    }
}

/// An append-only conversation with one model.
///
/// The session owns the provider-specific history, so blocks the harness does not understand
/// (thinking, fallback markers) are sent back exactly as received (ADR-003).
#[async_trait]
pub trait LlmSession: Send {
    /// Sends the conversation and appends the reply to it.
    async fn next_turn(&mut self) -> Result<AssistantTurn, LlmError>;
    /// Appends the results of the last turn's tool calls, in call order.
    fn push_tool_results(&mut self, outcomes: &[ToolOutcome]);
    /// Appends an operator note: a system message after a user turn, else a user message.
    fn push_system(&mut self, text: &str);
    /// Appends a user message (judge feedback, "continue").
    fn push_user(&mut self, text: &str);
    /// The conversation as sent to the provider, for the trace (redact before writing).
    fn transcript(&self) -> Value;
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Short name for logs and traces.
    fn name(&self) -> &str;
    /// Opens a new conversation.
    fn start(&self, setup: SessionSetup) -> Result<Box<dyn LlmSession>, LlmError>;
    /// One request whose answer is JSON that follows `schema`.
    async fn structured(&self, request: StructuredRequest) -> Result<(Value, Usage), LlmError>;
}
