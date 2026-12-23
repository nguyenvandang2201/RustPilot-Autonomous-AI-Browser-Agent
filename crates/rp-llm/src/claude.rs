//! Claude through the official `anthropic` SDK and `browser_toolset_20260801`.

use std::collections::BTreeMap;

use anthropic::Client;
use anthropic::types::beta::messages::{
    BetaBrowserToolset20260801, BetaCacheControl, BetaCacheControlEphemeral,
    BetaCacheControlEphemeralTtl, BetaContentBlock, BetaContextManagementConfig,
    BetaContextManagementConfigEdit, BetaEffortLevel, BetaFallbacksParam, BetaJsonOutputFormat,
    BetaMessage, BetaMessageParam, BetaOutputConfig, BetaSpeed, BetaStopReason,
    BetaThinkingConfigAdaptive, BetaThinkingConfigParam, BetaThinkingDisplayMode, BetaTool,
    BetaToolInputSchema, BetaToolResultBlockParam, BetaToolResultBlockParamContentItem,
    BetaWebSearchTool20260318, MessageCreateParams,
};
use async_trait::async_trait;
use rp_core::{ContentBlock, ToolCall, ToolOutcome};
use serde_json::{Value, json};

use crate::types::{
    AssistantTurn, ContextPolicy, LlmError, LlmProvider, LlmSession, Pricing, SessionSetup,
    SessionState, StopReason, StructuredRequest, Usage,
};

/// Beta header for server-side fallbacks after a refusal.
pub const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// Beta header for clearing old tool results (`clear_tool_uses_20250919`).
pub const CONTEXT_MANAGEMENT_BETA: &str = "context-management-2025-06-27";
/// Beta header for server-side compaction (`compact_20260112`).
pub const COMPACTION_BETA: &str = "compact-2026-01-12";

/// The Claude provider.
pub struct ClaudeProvider {
    client: Client,
    pricing: BTreeMap<String, Pricing>,
}

impl ClaudeProvider {
    /// Credentials come from `ANTHROPIC_API_KEY` or the `ant auth login` profile.
    pub fn from_env(pricing: BTreeMap<String, Pricing>) -> Result<Self, LlmError> {
        let client = Client::from_env().map_err(|e| {
            LlmError::Credentials(format!(
                "{e}. Run `ant auth login`, or set ANTHROPIC_API_KEY"
            ))
        })?;
        Ok(Self { client, pricing })
    }

    /// Uses a ready client (the SDK mock in tests).
    #[must_use]
    pub fn with_client(client: Client, pricing: BTreeMap<String, Pricing>) -> Self {
        Self { client, pricing }
    }
}

fn effort(level: Option<&str>) -> Option<BetaEffortLevel> {
    Some(match level? {
        "low" => BetaEffortLevel::Low,
        "medium" => BetaEffortLevel::Medium,
        "high" => BetaEffortLevel::High,
        "xhigh" => BetaEffortLevel::XHigh,
        "max" => BetaEffortLevel::Max,
        _ => return None,
    })
}

fn usage_of(reply: &BetaMessage, pricing: &BTreeMap<String, Pricing>, fast: bool) -> Usage {
    let u = &reply.usage;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    let input = n(u.input_tokens);
    let output = n(u.output_tokens);
    let read = n(u.cache_read_input_tokens.unwrap_or(0));
    let write = n(u.cache_creation_input_tokens.unwrap_or(0));
    // The hour-long cache is priced apart; without the split every write is a 5-minute one.
    let write_1h = u
        .cache_creation
        .as_ref()
        .map_or(0, |c| n(c.ephemeral_1h_input_tokens))
        .min(write);
    let model = reply.model.to_string();
    let cost = crate::config::price_for(pricing, &model).map_or(0.0, |p| {
        p.cost_of(input, output, read, write - write_1h, write_1h, fast)
    });
    Usage {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: read,
        cache_write_tokens: write,
        cost_usd: cost,
    }
}

/// The cache breakpoint of a conversation, living `ttl` (`1h`, else five minutes).
fn cache_control(ttl: Option<&str>) -> BetaCacheControl {
    match ttl {
        Some("1h") => BetaCacheControl::Ephemeral(
            BetaCacheControlEphemeral::new().ttl(BetaCacheControlEphemeralTtl::OneHour),
        ),
        _ => BetaCacheControl::ephemeral(),
    }
}

fn stop_of(reason: Option<&BetaStopReason>) -> StopReason {
    match reason {
        Some(BetaStopReason::ToolUse) => StopReason::ToolUse,
        Some(BetaStopReason::EndTurn) => StopReason::EndTurn,
        Some(BetaStopReason::PauseTurn) => StopReason::PauseTurn,
        Some(BetaStopReason::MaxTokens) => StopReason::MaxTokens,
        Some(BetaStopReason::Refusal) => StopReason::Refusal,
        _ => StopReason::Other,
    }
}

/// Keeps only the last attempt after a server-side fallback: earlier blocks came from the
/// model that refused and are not sent back (ADR-003).
fn drop_refused_attempt(reply: &mut BetaMessage) -> bool {
    match reply.content.iter().rposition(|b| b.kind() == "fallback") {
        Some(last) => {
            reply.content.drain(..last);
            true
        }
        None => false,
    }
}

/// Sorts SDK errors into ones a later retry may fix and the rest.
fn api_error(e: impl Into<anthropic::Error>) -> LlmError {
    let e: anthropic::Error = e.into();
    if e.is_retryable() {
        LlmError::Retryable(e.to_string())
    } else {
        LlmError::Api(e.to_string())
    }
}

/// Streams one request and returns the whole reply.
async fn stream(client: &Client, params: &MessageCreateParams) -> Result<BetaMessage, LlmError> {
    let mut s = client
        .beta()
        .messages()
        .create_stream(params)
        .accumulate()
        .await
        .map_err(api_error)?;
    while s.try_next().await.map_err(api_error)?.is_some() {}
    s.final_message().await.map_err(api_error)
}

/// The `context_management` edits for a policy, with the beta headers they need.
fn context_management(
    policy: &ContextPolicy,
) -> Option<(BetaContextManagementConfig, Vec<&'static str>)> {
    let mut config = BetaContextManagementConfig::new();
    let mut betas = Vec::new();
    if let Some(c) = &policy.clear_tool_uses {
        let mut edit = json!({
            "type": "clear_tool_uses_20250919",
            "trigger": { "type": "input_tokens", "value": c.trigger_tokens },
            "keep": { "type": "tool_uses", "value": c.keep_tool_uses },
            "clear_at_least": { "type": "input_tokens", "value": c.clear_at_least_tokens },
        });
        if !c.exclude_tools.is_empty() {
            edit["exclude_tools"] = json!(c.exclude_tools);
        }
        config = config.add_edit(BetaContextManagementConfigEdit::from_raw(edit));
        betas.push(CONTEXT_MANAGEMENT_BETA);
    }
    if let Some(tokens) = policy.compact_at_tokens {
        config = config.add_edit(BetaContextManagementConfigEdit::from_raw(json!({
            "type": "compact_20260112",
            "trigger": { "type": "input_tokens", "value": tokens },
        })));
        betas.push(COMPACTION_BETA);
    }
    (!betas.is_empty()).then_some((config, betas))
}

/// Builds the `tool_result` blocks for a batch, in call order.
pub(crate) fn tool_results(outcomes: &[ToolOutcome]) -> Vec<BetaToolResultBlockParam> {
    outcomes
        .iter()
        .map(|o| {
            let mut r = BetaToolResultBlockParam::new(o.call_id.clone());
            for block in &o.content {
                let raw = match block {
                    ContentBlock::Text { text } => json!({ "type": "text", "text": text }),
                    ContentBlock::Image {
                        media_type, data, ..
                    } => json!({
                        "type": "image",
                        "source": { "type": "base64", "media_type": media_type, "data": data }
                    }),
                };
                r = r.add_block(BetaToolResultBlockParamContentItem::from_raw(raw));
            }
            if let Some(state) = o.browser_state.as_ref().filter(|_| !o.is_error) {
                r = r.add_block(BetaToolResultBlockParamContentItem::from_raw(
                    browser_state_json(state),
                ));
            }
            if o.is_error {
                r = r.is_error(true);
            }
            if let Some(ts) = &o.toolset {
                r = r.toolset_name(ts.clone());
            }
            r
        })
        .collect()
}

/// The `browser_state` block; `state_changes` is left out when empty.
pub(crate) fn browser_state_json(state: &rp_core::BrowserState) -> Value {
    let mut v = json!({
        "type": "browser_state",
        "tabs": state.tabs,
    });
    if !state.state_changes.is_empty() {
        v["state_changes"] = json!(state.state_changes);
    }
    v
}

impl ClaudeProvider {
    fn base_params(
        &self,
        settings: &crate::types::ModelSettings,
        messages: Vec<BetaMessageParam>,
    ) -> MessageCreateParams {
        let mut config = BetaOutputConfig::new();
        if let Some(e) = effort(settings.effort.as_deref()) {
            config = config.effort(e);
        }
        let params = MessageCreateParams::new(
            settings.model.clone(),
            messages,
            i64::from(settings.max_tokens),
        )
        .add_beta(FALLBACK_BETA)
        .fallbacks(BetaFallbacksParam::Default)
        .output_config(config);
        if settings.fast() {
            params.speed(BetaSpeed::Fast)
        } else {
            params
        }
    }
}

#[async_trait]
impl LlmProvider for ClaudeProvider {
    fn name(&self) -> &str {
        "anthropic"
    }

    fn start(&self, setup: SessionSetup) -> Result<Box<dyn LlmSession>, LlmError> {
        let mut params = self
            .base_params(
                &setup.settings,
                vec![BetaMessageParam::user(setup.task.clone())],
            )
            .system(setup.system.clone())
            // Adaptive thinking (the only mode on Opus 5.5) with readable summaries for the trace.
            .thinking(BetaThinkingConfigParam::Adaptive(
                BetaThinkingConfigAdaptive::new()
                    .display(BetaThinkingDisplayMode::from_raw("summarized")),
            ))
            // Top-level auto-caching: the breakpoint follows the end of the growing history.
            .cache_control(cache_control(setup.settings.cache_ttl.as_deref()))
            .add_tool(BetaBrowserToolset20260801::new());
        if let Some((config, betas)) = context_management(&setup.context) {
            for b in betas {
                params = params.add_beta(b);
            }
            params = params.context_management(config);
        }
        if let Some(ws) = &setup.web_search {
            let mut tool = BetaWebSearchTool20260318::new().max_uses(i64::from(ws.max_uses.max(1)));
            if !ws.allowed_domains.is_empty() {
                tool = tool.allowed_domains(ws.allowed_domains.clone());
            } else if !ws.blocked_domains.is_empty() {
                tool = tool.blocked_domains(ws.blocked_domains.clone());
            }
            params = params.add_tool(tool);
        }
        // Tools sorted by name: a stable prefix for caching.
        let mut tools = setup.tools.clone();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        for t in tools {
            params = params.add_tool(
                BetaTool::new(t.name, BetaToolInputSchema::from_raw(t.input_schema))
                    .description(t.description)
                    .strict(true)
                    .eager_input_streaming(true),
            );
        }
        Ok(Box::new(ClaudeSession {
            client: self.client.clone(),
            pricing: self.pricing.clone(),
            params,
            last_role: Role::User,
            pending_notes: Vec::new(),
        }))
    }

    async fn structured(&self, request: StructuredRequest) -> Result<(Value, Usage), LlmError> {
        let mut config = BetaOutputConfig::new().format(BetaJsonOutputFormat::new(request.schema));
        if let Some(e) = effort(request.settings.effort.as_deref()) {
            config = config.effort(e);
        }
        let mut params = MessageCreateParams::new(
            request.settings.model.clone(),
            [BetaMessageParam::user(request.prompt)],
            i64::from(request.settings.max_tokens),
        )
        .system(request.system)
        .add_beta(FALLBACK_BETA)
        .fallbacks(BetaFallbacksParam::Default)
        .output_config(config);
        if request.settings.fast() {
            params = params.speed(BetaSpeed::Fast);
        }
        let mut reply = stream(&self.client, &params).await?;
        drop_refused_attempt(&mut reply);
        let usage = usage_of(&reply, &self.pricing, request.settings.fast());
        if stop_of(reply.stop_reason.as_ref()) == StopReason::Refusal {
            return Err(LlmError::Api("the model refused the request".into()));
        }
        let text = reply.text();
        let value = serde_json::from_str(&text)
            .map_err(|e| LlmError::Decode(format!("structured output is not JSON: {e}")))?;
        Ok((value, usage))
    }

    fn resume(&self, state: SessionState) -> Result<Box<dyn LlmSession>, LlmError> {
        if state.provider != self.name() {
            return Err(LlmError::Config(format!(
                "a conversation of {} cannot go on with Claude",
                state.provider
            )));
        }
        let bad = |what: &str| LlmError::Config(format!("the saved conversation has no {what}"));
        let mut body = state
            .head
            .get("params")
            .cloned()
            .ok_or_else(|| bad("params"))?;
        body.as_object_mut()
            .ok_or_else(|| bad("params object"))?
            .insert("messages".into(), Value::Array(state.messages));
        let mut params: MessageCreateParams = serde_json::from_value(body)
            .map_err(|e| LlmError::Config(format!("the saved conversation cannot be read: {e}")))?;
        // Beta headers are not part of the body.
        params.betas = state
            .head
            .get("betas")
            .cloned()
            .and_then(|b| serde_json::from_value(b).ok());
        let pending_notes = state
            .head
            .get("pending_notes")
            .cloned()
            .and_then(|n| serde_json::from_value(n).ok())
            .unwrap_or_default();
        let last_role = match state.head.get("last_role").and_then(Value::as_str) {
            Some("assistant") => Role::Assistant,
            _ => Role::User,
        };
        Ok(Box::new(ClaudeSession {
            client: self.client.clone(),
            pricing: self.pricing.clone(),
            params,
            last_role,
            pending_notes,
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
}

pub struct ClaudeSession {
    client: Client,
    pricing: BTreeMap<String, Pricing>,
    params: MessageCreateParams,
    last_role: Role,
    /// Operator notes waiting for the next request. A system message must follow a user message
    /// and be followed by the model's turn, so the notes are sent together just before it.
    pending_notes: Vec<String>,
}

impl ClaudeSession {
    fn push(&mut self, message: BetaMessageParam, role: Role) {
        let params = std::mem::replace(
            &mut self.params,
            MessageCreateParams::new(String::new(), Vec::<BetaMessageParam>::new(), 0),
        );
        self.params = params.add_message(message);
        self.last_role = role;
    }

    fn take_notes(&mut self) -> Option<String> {
        if self.pending_notes.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.pending_notes).join("\n\n"))
        }
    }

    fn flush_notes(&mut self) {
        let Some(notes) = self.take_notes() else {
            return;
        };
        if self.last_role == Role::User {
            self.push(BetaMessageParam::system(notes), Role::Assistant);
            // The system message must be followed by the model's turn: next_turn comes next.
        } else {
            self.push(
                BetaMessageParam::user(format!("[RustPilot] {notes}")),
                Role::User,
            );
        }
    }
}

#[async_trait]
impl LlmSession for ClaudeSession {
    async fn next_turn(&mut self) -> Result<AssistantTurn, LlmError> {
        self.flush_notes();
        let mut reply = stream(&self.client, &self.params).await?;
        let fell_back = drop_refused_attempt(&mut reply);
        // Compaction blocks stay in the history: the API uses them in place of what they summarize.
        let compacted = reply.content.iter().any(|b| b.kind() == "compaction");
        // The API rejects empty text blocks in requests.
        reply
            .content
            .retain(|b| !matches!(b, BetaContentBlock::Text(t) if t.text.is_empty()));

        let fast = matches!(
            self.params.speed,
            anthropic::Nullable::Some(BetaSpeed::Fast)
        );
        let usage = usage_of(&reply, &self.pricing, fast);
        let stop = stop_of(reply.stop_reason.as_ref());
        let thinking = reply
            .content
            .iter()
            .filter_map(|b| match b {
                BetaContentBlock::Thinking(t) if !t.thinking.is_empty() => Some(t.thinking.clone()),
                _ => None,
            })
            .collect();
        let tool_calls = reply
            .tool_uses()
            .map(|t| ToolCall {
                id: t.id.clone(),
                name: t.name.clone(),
                input: t.input.clone(),
                toolset: t.toolset_name.clone(),
            })
            .collect();
        let turn = AssistantTurn {
            text: reply.text(),
            thinking,
            tool_calls,
            stop,
            usage,
            model: reply.model.to_string(),
            fell_back,
            compacted,
        };
        if !reply.content.is_empty() {
            self.push(reply.into(), Role::Assistant);
        }
        Ok(turn)
    }

    fn push_tool_results(&mut self, outcomes: &[ToolOutcome]) {
        if outcomes.is_empty() {
            return;
        }
        let results = tool_results(outcomes);
        match self.take_notes() {
            // Notes from before the results ride along as a text block after them.
            Some(notes) => {
                let mut content: Vec<Value> = results
                    .iter()
                    .filter_map(|r| serde_json::to_value(r).ok())
                    .collect();
                content.push(json!({ "type": "text", "text": format!("[RustPilot] {notes}") }));
                self.push(
                    BetaMessageParam::from_raw(json!({ "role": "user", "content": content })),
                    Role::User,
                );
            }
            None => self.push(BetaMessageParam::user(results), Role::User),
        }
    }

    fn push_system(&mut self, text: &str) {
        self.pending_notes.push(text.to_owned());
    }

    fn push_user(&mut self, text: &str) {
        let text = match self.take_notes() {
            Some(notes) => format!("[RustPilot] {notes}\n\n{text}"),
            None => text.to_owned(),
        };
        self.push(BetaMessageParam::user(text), Role::User);
    }

    fn transcript(&self) -> Value {
        serde_json::to_value(&self.params).unwrap_or(Value::Null)
    }

    fn state(&self) -> Option<SessionState> {
        let mut params = serde_json::to_value(&self.params).ok()?;
        let messages = match params.as_object_mut()?.remove("messages")? {
            Value::Array(m) => m,
            _ => return None,
        };
        Some(SessionState {
            provider: "anthropic".into(),
            head: json!({
                "params": params,
                "betas": serde_json::to_value(&self.params.betas).ok()?,
                "pending_notes": self.pending_notes,
                "last_role": match self.last_role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                },
            }),
            messages,
        })
    }
}
