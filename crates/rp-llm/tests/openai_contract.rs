//! The OpenAI-compatible adapter against a local mock server.

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rp_core::{BrowserState, ContentBlock, TabEntry, ToolOutcome};
use rp_llm::{LlmProvider, ModelSettings, OpenAiProvider, SessionSetup, StopReason, tools};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn reply(body: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

#[tokio::test]
async fn tool_calls_round_trip() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(reply(json!({
            "model": "qwen3",
            "choices": [{
                "finish_reason": "tool_calls",
                "message": { "role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_1", "type": "function",
                    "function": { "name": "navigate", "arguments": "{\"url\":\"example.com\"}" }
                }]}
            }],
            "usage": { "prompt_tokens": 900, "completion_tokens": 30 }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(reply(json!({
            "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": "Done." } }],
            "usage": { "prompt_tokens": 1000, "completion_tokens": 5 }
        })))
        .mount(&server)
        .await;

    let provider = OpenAiProvider::new(
        format!("{}/v1", server.uri()),
        Some("test-key".into()),
        false,
    );
    let mut s = provider
        .start(SessionSetup {
            system: "sys".into(),
            task: "go".into(),
            tools: vec![tools::ask_human()],
            web_search: None,
            context: Default::default(),
            settings: ModelSettings {
                model: "qwen3".into(),
                effort: None,
                max_tokens: 1024,
                ..Default::default()
            },
        })
        .unwrap();
    let t = s.next_turn().await.unwrap();
    assert_eq!(t.stop, StopReason::ToolUse);
    assert_eq!(t.tool_calls[0].name, "navigate");
    assert_eq!(t.tool_calls[0].toolset.as_deref(), Some("browser"));
    assert_eq!(t.tool_calls[0].input["url"], "example.com");
    assert_eq!(t.usage.input_tokens, 900);

    s.push_tool_results(&[ToolOutcome {
        call_id: "call_1".into(),
        toolset: Some("browser".into()),
        is_error: false,
        content: vec![
            ContentBlock::Text {
                text: "Navigated.".into(),
            },
            ContentBlock::Image {
                media_type: "image/jpeg".into(),
                data: "AAAA".into(),
                width: 1,
                height: 1,
            },
        ],
        browser_state: Some(BrowserState {
            tabs: vec![TabEntry {
                tab_id: "tab-1".into(),
                title: "E".into(),
                url: "https://example.com/".into(),
                active: true,
            }],
            state_changes: vec![],
        }),
    }]);
    let t = s.next_turn().await.unwrap();
    assert_eq!(t.stop, StopReason::EndTurn);
    assert_eq!(t.text, "Done.");

    let requests = server.received_requests().await.unwrap();
    let first: serde_json::Value = requests[0].body_json().unwrap();
    let names: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert!(names.contains(&"read_page") && names.contains(&"ask_human"));
    assert_eq!(first["messages"][0]["role"], "system");
    let second: serde_json::Value = requests[1].body_json().unwrap();
    let tool_msg = &second["messages"][3];
    assert_eq!(tool_msg["role"], "tool");
    assert_eq!(tool_msg["tool_call_id"], "call_1");
    let text = tool_msg["content"].as_str().unwrap();
    assert!(
        text.contains("Navigated.")
            && text.contains("browser_state")
            && text.contains("cannot see images")
    );
}

#[tokio::test]
async fn http_errors_are_reported() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;
    let provider = OpenAiProvider::new(server.uri(), None, false);
    let mut s = provider
        .start(SessionSetup {
            system: "s".into(),
            task: "t".into(),
            tools: vec![],
            web_search: None,
            context: Default::default(),
            settings: ModelSettings {
                model: "m".into(),
                effort: None,
                max_tokens: 10,
                ..Default::default()
            },
        })
        .unwrap();
    let err = s.next_turn().await.unwrap_err().to_string();
    assert!(err.contains("500") && err.contains("boom"), "{err}");
}
