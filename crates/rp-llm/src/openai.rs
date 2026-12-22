//! OpenAI-compatible chat completions (vLLM, Ollama, LM Studio, ...) with plain function tools.
//!
//! Requests are not streamed: local servers differ a lot in how they stream tool calls, and a
//! local model has no request timeout to dodge. Images are sent only when `vision` is on.

use async_trait::async_trait;
use rp_core::{ContentBlock, ToolCall, ToolOutcome};
use serde_json::{Value, json};

use crate::tools::{browser_functions, is_browser_member};
use crate::types::{
    AssistantTurn, CustomTool, LlmError, LlmProvider, LlmSession, SessionSetup, StopReason,
    StructuredRequest, Usage,
};

#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    http: reqwest::Client,
    base_url: String,
    api_key: Option<String>,
    vision: bool,
}

impl OpenAiProvider {
    /// `base_url` is the API root, e.g. `http://localhost:11434/v1`.
    #[must_use]
    pub fn new(base_url: impl Into<String>, api_key: Option<String>, vision: bool) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key,
            vision,
        }
    }
}

fn function(t: &CustomTool) -> Value {
    json!({
        "type": "function",
        "function": { "name": t.name, "description": t.description, "parameters": t.input_schema }
    })
}

async fn post(p: &OpenAiProvider, body: &Value) -> Result<Value, LlmError> {
    let mut req = p
        .http
        .post(format!("{}/chat/completions", p.base_url))
        .json(body);
    if let Some(key) = &p.api_key {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await.map_err(|e| {
        if e.is_timeout() || e.is_connect() || e.is_request() {
            LlmError::Retryable(e.to_string())
        } else {
            LlmError::Api(e.to_string())
        }
    })?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| LlmError::Api(e.to_string()))?;
    if !status.is_success() {
        let excerpt: String = text.chars().take(500).collect();
        let msg = format!("HTTP {status}: {excerpt}");
        return Err(
            if status.as_u16() == 429 || status.as_u16() == 408 || status.is_server_error() {
                LlmError::Retryable(msg)
            } else {
                LlmError::Api(msg)
            },
        );
    }
    serde_json::from_str(&text).map_err(|e| LlmError::Decode(e.to_string()))
}

fn usage_of(v: &Value) -> Usage {
    let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
    Usage {
        input_tokens: n("prompt_tokens"),
        output_tokens: n("completion_tokens"),
        cache_read_tokens: v["usage"]["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
        ..Usage::default()
    }
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai"
    }

    fn start(&self, setup: SessionSetup) -> Result<Box<dyn LlmSession>, LlmError> {
        let mut tools: Vec<Value> = browser_functions().iter().map(function).collect();
        let mut own = setup.tools.clone();
        own.sort_by(|a, b| a.name.cmp(&b.name));
        tools.extend(own.iter().map(function));
        Ok(Box::new(OpenAiSession {
            provider: self.clone(),
            model: setup.settings.model.clone(),
            max_tokens: setup.settings.max_tokens,
            tools,
            messages: vec![
                json!({ "role": "system", "content": setup.system }),
                json!({ "role": "user", "content": setup.task }),
            ],
        }))
    }

    async fn structured(&self, request: StructuredRequest) -> Result<(Value, Usage), LlmError> {
        let body = json!({
            "model": request.settings.model,
            "max_tokens": request.settings.max_tokens,
            "messages": [
                { "role": "system", "content": request.system },
                { "role": "user", "content": request.prompt }
            ],
            "response_format": {
                "type": "json_schema",
                "json_schema": { "name": "answer", "schema": request.schema, "strict": true }
            }
        });
        let v = post(self, &body).await?;
        let text = v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default();
        let value = serde_json::from_str(text)
            .map_err(|e| LlmError::Decode(format!("structured output is not JSON: {e}")))?;
        Ok((value, usage_of(&v)))
    }
}

pub struct OpenAiSession {
    provider: OpenAiProvider,
    model: String,
    max_tokens: u32,
    tools: Vec<Value>,
    messages: Vec<Value>,
}

#[async_trait]
impl LlmSession for OpenAiSession {
    async fn next_turn(&mut self) -> Result<AssistantTurn, LlmError> {
        let body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "messages": self.messages,
            "tools": self.tools,
        });
        let v = post(&self.provider, &body).await?;
        let choice = &v["choices"][0];
        let message = choice["message"].clone();
        if message.is_null() {
            return Err(LlmError::Decode("the reply has no message".into()));
        }
        let mut tool_calls = Vec::new();
        for c in message["tool_calls"].as_array().into_iter().flatten() {
            let name = c["function"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let args = c["function"]["arguments"].as_str().unwrap_or("{}");
            // Malformed arguments go to the executor as-is; it answers with an input error.
            let input = serde_json::from_str(args).unwrap_or_else(|_| json!({ "_raw": args }));
            tool_calls.push(ToolCall {
                id: c["id"].as_str().unwrap_or_default().to_owned(),
                toolset: is_browser_member(&name).then(|| "browser".to_owned()),
                name,
                input,
            });
        }
        let stop = match choice["finish_reason"].as_str() {
            _ if !tool_calls.is_empty() => StopReason::ToolUse,
            Some("stop") => StopReason::EndTurn,
            Some("length") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::Refusal,
            _ => StopReason::Other,
        };
        let mut kept = json!({ "role": "assistant", "content": message["content"] });
        if !message["tool_calls"].is_null() {
            kept["tool_calls"] = message["tool_calls"].clone();
        }
        self.messages.push(kept);
        Ok(AssistantTurn {
            text: message["content"].as_str().unwrap_or_default().to_owned(),
            thinking: message["reasoning_content"]
                .as_str()
                .map(|t| vec![t.to_owned()])
                .unwrap_or_default(),
            tool_calls,
            stop,
            usage: usage_of(&v),
            model: v["model"].as_str().unwrap_or(&self.model).to_owned(),
            fell_back: false,
            compacted: false,
        })
    }

    fn push_tool_results(&mut self, outcomes: &[ToolOutcome]) {
        let mut images = Vec::new();
        for o in outcomes {
            let mut text = o.joined_text();
            if let Some(state) = o.browser_state.as_ref().filter(|_| !o.is_error) {
                text.push_str("\n\n");
                text.push_str(&crate::claude::browser_state_json(state).to_string());
            }
            for b in &o.content {
                if let ContentBlock::Image {
                    media_type, data, ..
                } = b
                {
                    if self.provider.vision {
                        images.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{media_type};base64,{data}") }
                        }));
                    } else {
                        text.push_str("\n[A screenshot was taken, but this model cannot see images: use read_page.]");
                    }
                }
            }
            if o.is_error && !text.starts_with("Error") {
                text = format!("Error: {text}");
            }
            self.messages
                .push(json!({ "role": "tool", "tool_call_id": o.call_id, "content": text }));
        }
        // Tool messages carry text only; screenshots follow in one user message.
        if !images.is_empty() {
            let mut content =
                vec![json!({ "type": "text", "text": "Screenshots from the calls above." })];
            content.extend(images);
            self.messages
                .push(json!({ "role": "user", "content": content }));
        }
    }

    fn push_system(&mut self, text: &str) {
        self.messages
            .push(json!({ "role": "system", "content": text }));
    }

    fn push_user(&mut self, text: &str) {
        self.messages
            .push(json!({ "role": "user", "content": text }));
    }

    fn transcript(&self) -> Value {
        json!({ "model": self.model, "messages": self.messages })
    }
}
