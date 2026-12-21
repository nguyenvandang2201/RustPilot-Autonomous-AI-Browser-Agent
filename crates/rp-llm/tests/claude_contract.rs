//! The Claude adapter against the SDK's mock transport: request bodies follow the browser
//! toolset contract and the API rules in CLAUDE.md, and the history stays append-only.

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use anthropic::transport::mock::MockHttpClient;
use anthropic::types::beta::messages::{BetaMessage, BetaToolUseBlockParam};
use rp_core::{BrowserState, ContentBlock, StateChange, TabEntry, ToolOutcome};
use rp_llm::{
    ClaudeProvider, LlmProvider, ModelSettings, Pricing, SessionSetup, StopReason,
    StructuredRequest, tools,
};
use serde_json::{Value, json};

fn settings() -> ModelSettings {
    ModelSettings {
        model: "claude-opus-5-5".into(),
        effort: Some("medium".into()),
        max_tokens: 32000,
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
