//! The Claude adapter against the SDK's mock transport: request bodies follow the browser
//! toolset contract and the API rules in CLAUDE.md, and the history stays append-only.

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use anthropic::transport::mock::MockHttpClient;
use anthropic::types::beta::messages::{BetaMessage, BetaToolUseBlockParam};
use rp_core::{BrowserState, ContentBlock, StateChange, TabEntry, ToolOutcome};
use rp_llm::{
    ClaudeProvider, ClearToolUses, ContextPolicy, LlmError, LlmProvider, ModelSettings, Pricing,
    SessionSetup, StopReason, StructuredRequest, tools,
};
use serde_json::{Value, json};

fn settings() -> ModelSettings {
    ModelSettings {
        model: "claude-opus-5-5".into(),
        effort: Some("medium".into()),
        max_tokens: 32000,
        ..Default::default()
    }
}

fn pricing() -> BTreeMap<String, Pricing> {
    BTreeMap::from([(
        "claude-opus-5-5".to_owned(),
        Pricing {
            input: 4.0,
            output: 20.0,
            cache_read: 0.2,
            cache_write: 5.0,
            cache_write_1h: None,
            fast_multiplier: None,
        },
    )])
}

fn call(id: &str, name: &str, input: Value, toolset: bool) -> BetaToolUseBlockParam {
    let b = BetaToolUseBlockParam::builder()
        .id(id)
        .name(name)
        .input(input)
        .build();
    if toolset {
        b.toolset_name("browser")
    } else {
        b
    }
}

/// The server-sent events of a whole message, with the given usage.
fn events(message: &BetaMessage, usage: Value) -> Vec<(String, Value)> {
    let mut whole = serde_json::to_value(message).unwrap();
    let blocks = whole["content"].take();
    let stop_reason = whole["stop_reason"].take();
    whole["content"] = json!([]);
    whole["stop_reason"] = Value::Null;
    whole["model"] = json!("claude-opus-5-5");
    whole["usage"] = usage.clone();
    let mut out = vec![(
        "message_start".to_owned(),
        json!({ "type": "message_start", "message": whole }),
    )];
    for (index, block) in blocks.as_array().unwrap().iter().enumerate() {
        let mut start = block.clone();
        let delta = match block["type"].as_str() {
            Some("text") => {
                start["text"] = json!("");
                Some(json!({ "type": "text_delta", "text": block["text"] }))
            }
            Some("tool_use") => {
                start["input"] = json!({});
                Some(
                    json!({ "type": "input_json_delta", "partial_json": block["input"].to_string() }),
                )
            }
            _ => None,
        };
        out.push((
            "content_block_start".into(),
            json!({ "type": "content_block_start", "index": index, "content_block": start }),
        ));
        if let Some(d) = delta {
            out.push((
                "content_block_delta".into(),
                json!({ "type": "content_block_delta", "index": index, "delta": d }),
            ));
        }
        out.push((
            "content_block_stop".into(),
            json!({ "type": "content_block_stop", "index": index }),
        ));
    }
    out.push((
        "message_delta".into(),
        json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason, "stop_sequence": null }, "usage": usage }),
    ));
    out.push(("message_stop".into(), json!({ "type": "message_stop" })));
    out
}

fn usage(input: u64, output: u64, read: u64, write: u64) -> Value {
    json!({ "input_tokens": input, "output_tokens": output, "cache_read_input_tokens": read, "cache_creation_input_tokens": write })
}

#[tokio::test]
async fn a_session_follows_the_contract() {
    let mock = MockHttpClient::new();
    mock.push_events(events(
        &BetaMessage::mock([
            call("toolu_1", "navigate", json!({ "url": "example.com" }), true),
            call(
                "toolu_2",
                "ask_human",
                json!({ "question": "Which size?" }),
                false,
            ),
        ]),
        usage(1000, 200, 0, 3000),
    ));
    mock.push_events(events(
        &BetaMessage::mock("Done: size M is in the cart."),
        usage(50, 20, 4000, 100),
    ));

    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "You are RustPilot.".into(),
            task: "Buy a shirt.".into(),
            tools: vec![tools::ask_human()],
            settings: settings(),
            web_search: None,
            context: Default::default(),
        })
        .unwrap();

    let turn = session.next_turn().await.unwrap();
    assert_eq!(turn.stop, StopReason::ToolUse);
    assert_eq!(turn.tool_calls.len(), 2);
    assert_eq!(turn.tool_calls[0].toolset.as_deref(), Some("browser"));
    assert_eq!(turn.tool_calls[1].toolset, None);
    // 1000 * 4 + 200 * 20 + 3000 * 5 per million.
    assert!(
        (turn.usage.cost_usd - 0.023).abs() < 1e-9,
        "{}",
        turn.usage.cost_usd
    );

    let state = BrowserState {
        tabs: vec![TabEntry {
            tab_id: "tab-1".into(),
            title: "Example".into(),
            url: "https://example.com/".into(),
            active: true,
        }],
        state_changes: vec![StateChange::TabOpened {
            tab_id: "tab-1".into(),
        }],
    };
    session.push_tool_results(&[
        ToolOutcome {
            call_id: "toolu_1".into(),
            toolset: Some("browser".into()),
            is_error: false,
            content: vec![
                ContentBlock::Text {
                    text: "Navigated.".into(),
                },
                ContentBlock::Image {
                    media_type: "image/jpeg".into(),
                    data: "AAAA".into(),
                    width: 1280,
                    height: 800,
                },
            ],
            browser_state: Some(state),
        },
        ToolOutcome {
            call_id: "toolu_2".into(),
            toolset: None,
            is_error: false,
            content: vec![ContentBlock::Text { text: "M".into() }],
            browser_state: None,
        },
    ]);
    session.push_system("You repeated the same action three times.");
    let turn = session.next_turn().await.unwrap();
    assert_eq!(turn.stop, StopReason::EndTurn);
    assert_eq!(turn.text, "Done: size M is in the cart.");

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    let first = requests[0].json();
    assert_eq!(first["model"], "claude-opus-5-5");
    assert_eq!(first["stream"], true);
    assert_eq!(first["fallbacks"], "default");
    assert_eq!(first["cache_control"]["type"], "ephemeral");
    assert_eq!(first["thinking"]["type"], "adaptive");
    assert_eq!(first["output_config"]["effort"], "medium");
    assert_eq!(first["system"], "You are RustPilot.");
    for banned in ["temperature", "top_p", "top_k", "tool_choice"] {
        assert!(first.get(banned).is_none(), "{banned} must not be sent");
    }
    assert!(
        requests[0]
            .header("anthropic-beta")
            .unwrap_or_default()
            .contains("server-side-fallback-2026-07-01")
    );
    let tools = first["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .any(|t| t["type"] == "browser_toolset_20260801")
    );
    let ask = tools.iter().find(|t| t["name"] == "ask_human").unwrap();
    assert_eq!(ask["strict"], true);
    assert_eq!(ask["eager_input_streaming"], true);

    let second = requests[1].json();
    let messages = second["messages"].as_array().unwrap();
    // task, assistant tool calls, tool results, the operator note.
    assert_eq!(messages.len(), 4, "{messages:#?}");
    let results = messages[2]["content"].as_array().unwrap();
    assert_eq!(results[0]["type"], "tool_result");
    assert_eq!(results[0]["toolset_name"], "browser");
    let kinds: Vec<&str> = results[0]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["type"].as_str())
        .collect();
    assert_eq!(kinds, ["text", "image", "browser_state"]);
    let state = &results[0]["content"][2];
    assert_eq!(state["tabs"][0]["active"], true);
    assert_eq!(state["state_changes"][0]["type"], "tab_opened");
    assert!(
        results[1].get("toolset_name").is_none_or(Value::is_null),
        "own tools have no toolset"
    );
    assert_eq!(messages[3]["role"], "system");

    // Append-only: the second request starts with the first one's messages.
    let before = first["messages"].as_array().unwrap();
    assert_eq!(&messages[..before.len()], &before[..]);
    // The transcript is the conversation as sent.
    assert!(session.transcript()["messages"].as_array().unwrap().len() >= 4);
}

#[tokio::test]
async fn notes_after_the_models_turn_go_in_a_user_message() {
    let mock = MockHttpClient::new();
    mock.push_events(events(
        &BetaMessage::mock("The price is 10."),
        usage(10, 5, 0, 0),
    ));
    mock.push_events(events(
        &BetaMessage::mock("The price is 12, checked."),
        usage(10, 5, 0, 0),
    ));
    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            settings: settings(),
            web_search: None,
            context: Default::default(),
        })
        .unwrap();
    session.next_turn().await.unwrap();
    // A system message may not follow the assistant: judge feedback becomes a user message.
    session.push_system("The judge says: the price on the page is 12.");
    session.next_turn().await.unwrap();
    let body = mock.requests()[1].json();
    let last = body["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["role"], "user");
    assert!(
        last["content"]
            .to_string()
            .contains("[RustPilot] The judge says")
    );
}

#[tokio::test]
async fn web_search_is_offered_only_when_turned_on() {
    let mock = MockHttpClient::new();
    for _ in 0..2 {
        mock.push_events(events(&BetaMessage::mock("ok"), usage(10, 5, 0, 0)));
    }
    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    for web_search in [
        None,
        Some(rp_llm::WebSearch {
            max_uses: 3,
            allowed_domains: vec!["gso.gov.vn".into()],
            blocked_domains: vec!["ignored.test".into()],
        }),
    ] {
        let mut session = provider
            .start(SessionSetup {
                system: "s".into(),
                task: "t".into(),
                tools: vec![],
                settings: settings(),
                web_search,
                context: Default::default(),
            })
            .unwrap();
        session.next_turn().await.unwrap();
    }
    let requests = mock.requests();
    let search = |i: usize| {
        requests[i].json()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["type"] == "web_search_20260318")
            .cloned()
    };
    assert!(search(0).is_none());
    let tool = search(1).unwrap();
    assert_eq!(tool["name"], "web_search");
    assert_eq!(tool["max_uses"], 3);
    assert_eq!(tool["allowed_domains"], json!(["gso.gov.vn"]));
    assert!(
        tool.get("blocked_domains")
            .is_none_or(serde_json::Value::is_null)
    );
}

#[tokio::test]
async fn structured_requests_return_json() {
    let mock = MockHttpClient::new();
    mock.push_events(events(
        &BetaMessage::mock(r#"{"pass": true, "feedback": ""}"#),
        usage(100, 10, 0, 0),
    ));
    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let schema = json!({ "type": "object", "properties": { "pass": { "type": "boolean" }, "feedback": { "type": "string" } }, "required": ["pass", "feedback"], "additionalProperties": false });
    let (v, u) = provider
        .structured(StructuredRequest {
            system: "judge".into(),
            prompt: "p".into(),
            schema: schema.clone(),
            settings: settings(),
        })
        .await
        .unwrap();
    assert_eq!(v["pass"], true);
    assert_eq!(u.input_tokens, 100);
    let body = mock.requests()[0].json();
    assert_eq!(body["output_config"]["format"]["type"], "json_schema");
    assert_eq!(body["output_config"]["format"]["schema"], schema);
    assert_eq!(body["stream"], true);
}

fn sse(events: &[(String, Value)]) -> String {
    events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect()
}

#[tokio::test]
async fn context_management_is_requested_and_compaction_blocks_are_kept() {
    let mock = MockHttpClient::new();
    let mut reply = events(
        &BetaMessage::mock("Working on it."),
        usage(160_000, 300, 0, 0),
    );
    // A compaction block before the text: the API summarized the earlier conversation.
    let compaction = json!({
        "type": "content_block_start",
        "index": 0,
        "content_block": { "type": "compaction", "content": "Summary of steps 1-40." }
    });
    reply.insert(1, ("content_block_start".into(), compaction));
    reply.insert(
        2,
        (
            "content_block_stop".into(),
            json!({ "type": "content_block_stop", "index": 0 }),
        ),
    );
    for (_, e) in reply.iter_mut().skip(3) {
        if let Some(i) = e.get("index").and_then(Value::as_u64) {
            e["index"] = json!(i + 1);
        }
    }
    mock.push_events(reply);
    mock.push_events(events(&BetaMessage::mock("Done."), usage(5_000, 10, 0, 0)));

    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            settings: settings(),
            web_search: None,
            context: ContextPolicy {
                clear_tool_uses: Some(ClearToolUses {
                    trigger_tokens: 80_000,
                    keep_tool_uses: 6,
                    clear_at_least_tokens: 20_000,
                    exclude_tools: vec!["save_finding".into()],
                }),
                compact_at_tokens: Some(150_000),
            },
        })
        .unwrap();
    let turn = session.next_turn().await.unwrap();
    assert!(turn.compacted);
    assert_eq!(turn.text, "Working on it.");
    session.push_user("Continue.");
    let turn = session.next_turn().await.unwrap();
    assert!(!turn.compacted);

    let requests = mock.requests();
    let first = requests[0].json();
    let edits = first["context_management"]["edits"].as_array().unwrap();
    assert_eq!(edits[0]["type"], "clear_tool_uses_20250919");
    assert_eq!(edits[0]["trigger"]["value"], 80_000);
    assert_eq!(edits[0]["keep"]["type"], "tool_uses");
    assert_eq!(edits[0]["exclude_tools"][0], "save_finding");
    assert_eq!(edits[1]["type"], "compact_20260112");
    assert_eq!(edits[1]["trigger"]["value"], 150_000);
    let betas = requests[0].header("anthropic-beta").unwrap_or_default();
    for b in [
        "server-side-fallback-2026-07-01",
        "context-management-2025-06-27",
        "compact-2026-01-12",
    ] {
        assert!(betas.contains(b), "{b} missing from {betas}");
    }
    // The compaction block goes back to the API exactly as received.
    let second = requests[1].json();
    let assistant = &second["messages"][1]["content"];
    assert_eq!(assistant[0]["type"], "compaction");
    assert_eq!(assistant[0]["content"], "Summary of steps 1-40.");
}

#[tokio::test]
async fn sessions_without_a_policy_send_no_context_management() {
    let mock = MockHttpClient::new();
    mock.push_events(events(&BetaMessage::mock("ok"), usage(1, 1, 0, 0)));
    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            settings: settings(),
            web_search: None,
            context: ContextPolicy::default(),
        })
        .unwrap();
    session.next_turn().await.unwrap();
    let req = mock.last_request();
    assert!(req.json().get("context_management").is_none());
    assert!(
        !req.header("anthropic-beta")
            .unwrap_or_default()
            .contains("compact")
    );
}

#[tokio::test]
async fn overload_and_rate_limits_are_retryable_and_leave_the_history_unchanged() {
    let mock = MockHttpClient::new();
    let overloaded = json!({ "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } });
    // The SDK retries twice by itself; the third failure reaches RustPilot.
    for _ in 0..3 {
        mock.push_json(529, overloaded.clone());
    }
    mock.push_json(
        400,
        json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "bad" } }),
    );
    mock.push_events(events(&BetaMessage::mock("ok"), usage(1, 1, 0, 0)));
    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            settings: settings(),
            web_search: None,
            context: ContextPolicy::default(),
        })
        .unwrap();
    session.push_system("note");
    let err = session.next_turn().await.unwrap_err();
    assert!(err.is_retryable(), "{err}");
    let err = session.next_turn().await.unwrap_err();
    assert!(
        matches!(err, LlmError::Api(_)),
        "a 400 is not retried: {err}"
    );
    let turn = session.next_turn().await.unwrap();
    assert_eq!(turn.text, "ok");
    // Failed attempts added nothing: the last request has the task and the note only.
    let messages = mock.last_request().json()["messages"].clone();
    assert_eq!(messages.as_array().unwrap().len(), 2, "{messages:#}");
    assert_eq!(messages[1]["role"], "system");
}

/// Chaos: a real HTTP server that answers 429, 500 and 529 before it answers properly.
#[tokio::test]
async fn real_http_errors_from_the_api_are_classified() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let err = |status: u16, kind: &str| {
        ResponseTemplate::new(status)
            .insert_header("content-type", "application/json")
            .insert_header("retry-after-ms", "1")
            .set_body_json(json!({ "type": "error", "error": { "type": kind, "message": kind } }))
    };
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(err(429, "rate_limit_error"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(err(500, "api_error"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(err(529, "overloaded_error"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse(&events(
                    &BetaMessage::mock("recovered"),
                    usage(1, 1, 0, 0),
                ))),
        )
        .mount(&server)
        .await;

    let client = anthropic::Client::builder()
        .base_url(server.uri())
        .api_key("test-key")
        .max_retries(0)
        .build()
        .unwrap();
    let provider = ClaudeProvider::with_client(client, pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            settings: settings(),
            web_search: None,
            context: ContextPolicy::default(),
        })
        .unwrap();
    for status in [429, 500, 529] {
        let e = session.next_turn().await.unwrap_err();
        assert!(e.is_retryable(), "{status}: {e}");
    }
    assert_eq!(session.next_turn().await.unwrap().text, "recovered");
}

/// Phase 6: a conversation saved on one worker goes on on another exactly as it was: the
/// same body (thinking and tool blocks verbatim), the same beta headers, the pending notes.
#[tokio::test]
async fn a_saved_conversation_goes_on_verbatim_elsewhere() {
    let first = MockHttpClient::new();
    first.push_events(events(
        &BetaMessage::mock([call(
            "toolu_1",
            "navigate",
            json!({ "url": "shop.test" }),
            true,
        )]),
        usage(100, 20, 0, 0),
    ));
    first.push_events(events(&BetaMessage::mock("Done."), usage(10, 5, 0, 0)));
    let provider = ClaudeProvider::with_client(first.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![tools::ask_human()],
            settings: settings(),
            web_search: None,
            context: ContextPolicy {
                clear_tool_uses: None,
                compact_at_tokens: Some(150_000),
            },
        })
        .unwrap();
    let turn = session.next_turn().await.unwrap();
    session.push_tool_results(&[ToolOutcome::text(&turn.tool_calls[0], "Navigated.")]);
    session.push_system("A note not sent yet.");

    // Saved, written out as JSON, and read back by another process.
    let state = session.state().unwrap();
    assert_eq!(state.provider, "anthropic");
    assert_eq!(state.messages.len(), 3, "task, tool use, tool results");
    let saved = serde_json::to_string(&state).unwrap();

    let second = MockHttpClient::new();
    second.push_events(events(&BetaMessage::mock("Done."), usage(10, 5, 0, 0)));
    let other = ClaudeProvider::with_client(second.client(), pricing());
    let mut resumed = other.resume(serde_json::from_str(&saved).unwrap()).unwrap();

    session.next_turn().await.unwrap();
    resumed.next_turn().await.unwrap();
    let (a, b) = (&first.requests()[1], &second.requests()[0]);
    assert_eq!(a.json(), b.json());
    assert_eq!(a.header("anthropic-beta"), b.header("anthropic-beta"));
    assert!(a.json().to_string().contains("A note not sent yet."));

    // A conversation of another provider is refused.
    let mut wrong = state.clone();
    wrong.provider = "openai".into();
    assert!(matches!(other.resume(wrong), Err(LlmError::Config(_))));
}

#[tokio::test]
async fn the_hour_long_cache_and_fast_mode_are_asked_for_and_priced() {
    let mock = MockHttpClient::new();
    // 3000 tokens written to the cache, 2000 of them for an hour.
    let mut u = usage(1000, 200, 0, 3000);
    u["cache_creation"] =
        json!({ "ephemeral_5m_input_tokens": 1000, "ephemeral_1h_input_tokens": 2000 });
    mock.push_events(events(&BetaMessage::mock("Done."), u));
    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            settings: ModelSettings {
                cache_ttl: Some("1h".into()),
                speed: Some("fast".into()),
                ..settings()
            },
            web_search: None,
            context: Default::default(),
        })
        .unwrap();
    let turn = session.next_turn().await.unwrap();
    let body = mock.requests()[0].json();
    assert_eq!(
        body["cache_control"],
        json!({ "type": "ephemeral", "ttl": "1h" })
    );
    assert_eq!(body["speed"], "fast");
    assert!(body.get("temperature").is_none());
    // (1000 × 4 + 200 × 20 + 1000 × 5 + 2000 × 8) / 1e6, twice in fast mode.
    let standard = (1000.0 * 4.0 + 200.0 * 20.0 + 1000.0 * 5.0 + 2000.0 * 8.0) / 1e6;
    assert!(
        (turn.usage.cost_usd - 2.0 * standard).abs() < 1e-9,
        "{}",
        turn.usage.cost_usd
    );

    // By default: the five-minute cache, standard speed.
    let mock = MockHttpClient::new();
    mock.push_events(events(&BetaMessage::mock("Done."), usage(10, 5, 0, 0)));
    let provider = ClaudeProvider::with_client(mock.client(), pricing());
    let mut session = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            settings: settings(),
            web_search: None,
            context: Default::default(),
        })
        .unwrap();
    session.next_turn().await.unwrap();
    let body = mock.requests()[0].json();
    assert_eq!(body["cache_control"], json!({ "type": "ephemeral" }));
    assert!(body.get("speed").is_none());
}

#[test]
fn unknown_cost_settings_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("llm.toml");
    for (field, value) in [
        ("cache_ttl", "\"2h\""),
        ("speed", "\"turbo\""),
        ("effort", "\"huge\""),
    ] {
        std::fs::write(
            &path,
            format!(
                "default_profile = \"c\"\n[profiles.c]\nprovider = \"anthropic\"\n\
                 [profiles.c.actor]\nmodel = \"claude-opus-5-5\"\nmax_tokens = 100\n{field} = {value}\n\
                 [profiles.c.judge]\nmodel = \"claude-opus-5-5\"\nmax_tokens = 100\n"
            ),
        )
        .unwrap();
        let err = rp_llm::LlmConfig::load(Some(&path))
            .unwrap_err()
            .to_string();
        assert!(err.contains(field), "{err}");
    }
}
