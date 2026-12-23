//! LLM providers: Claude via the official `anthropic` SDK, OpenAI-compatible endpoints,
//! and record/replay of runs.

pub mod claude;
pub mod config;
pub mod openai;
pub mod replay;
pub mod tools;
pub mod types;

pub use claude::ClaudeProvider;
pub use config::{LlmConfig, Profile, ProviderKind};
pub use openai::OpenAiProvider;
pub use replay::{RecordingProvider, ReplayProvider};
pub use types::{
    AssistantTurn, ClearToolUses, ContextPolicy, CustomTool, LlmError, LlmProvider, LlmSession,
    ModelSettings, Pricing, SessionSetup, SessionState, StopReason, StructuredRequest, Usage,
    WebSearch,
};
