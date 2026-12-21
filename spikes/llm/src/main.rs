//! Phase 0 spike: one `browser_toolset_20260801` round trip through the official `anthropic` SDK.
//!
//! By default the spike talks to the SDK's mock HTTP client, so it needs no API key and costs
//! nothing: the mock plays Claude's side (a batch of browser member calls, then a final answer),
//! a fake executor plays the browser, and the spike then checks the request bodies the SDK sent.
//!
//! `--live` sends the same loop to the real Claude API (credentials from `ant auth login` or
//! `ANTHROPIC_API_KEY`). The browser is still the fake one, so this only checks the protocol.

use anthropic::Client;
use anthropic::transport::mock::MockHttpClient;
use anthropic::types::beta::messages::{
    BetaBrowserStateBlockParam, BetaBrowserStateTabEntry, BetaBrowserToolset20260801,
    BetaCacheControl, BetaContentBlock, BetaFallbacksParam, BetaMessage, BetaMessageParam,
    BetaStopReason, BetaToolResultBlockParam, BetaToolUseBlock, BetaToolUseBlockParam,
    MessageCreateParams,
};
use anyhow::{Context as _, bail, ensure};
use clap::Parser;
use serde_json::{Value, json};

/// The exact text the browser toolset contract requires for calls skipped after a failure.
const HALT_TEXT: &str = "Not executed: an earlier action in this turn failed.";
const MODEL: &str = "claude-opus-5-5";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

#[derive(Debug, Parser)]
#[command(about = "Browser-toolset round trip through the anthropic SDK (mocked by default)")]
struct Args {
    /// Call the real Claude API instead of the mock (costs a few cents).
    #[arg(long)]
    live: bool,
    /// Stop after this many model turns.
    #[arg(long, default_value_t = 6)]
    max_turns: u32,
    /// The task given to the model.
    #[arg(
        long,
        default_value = "Open example.com and follow its 'More information' link."
    )]
    task: String,
}

/// A one-tab browser stand-in that implements three toolset members.
struct FakeBrowser {
    url: String,
    title: String,
}

impl FakeBrowser {
    fn new() -> Self {
        Self {
            url: "about:blank".into(),
            title: "New Tab".into(),
        }
    }

    fn state(&self) -> BetaBrowserStateBlockParam {
        let tab = BetaBrowserStateTabEntry::builder()
            .tab_id("tab-1")
            .title(self.title.clone())
            .url(self.url.clone())
            .build()
            .active(true);
        BetaBrowserStateBlockParam::new([tab])
    }

    /// Runs one member call. `Err` carries the text returned to the model with `is_error`.
    fn execute(&mut self, call: &BetaToolUseBlock) -> Result<BetaToolResultBlockParam, String> {
        match call.name.as_str() {
            "navigate" => {
                let raw = call.input["url"]
                    .as_str()
                    .ok_or("Error: navigate needs a `url`.")?;
                let url = normalize_url(raw)?;
                self.url = url.clone();
                self.title = "Example Domain".into();
                Ok(call
                    .result(format!("Navigated to {url}."))
                    .add_block(self.state()))
            }
            "read_page" => Ok(call.result(
                "heading \"Example Domain\" [ref_1]\nlink \"More information...\" [ref_2]",
            )),
            "left_click" => match call.input["target"]["ref"].as_str() {
                Some("ref_2") => {
                    self.url = "https://www.iana.org/help/example-domains".into();
                    self.title = "Example Domains".into();
                    Ok(call
                        .result("Clicked element ref_2.")
                        .add_block(self.state()))
                }
                Some(other) => Err(format!(
                    "Error: {other} is stale or not found on the current page. \
                     Re-read the page to get fresh references."
                )),
                None => Err("Error: this spike only supports ref targets.".into()),
            },
            other => Err(format!(
                "Error: `{other}` is not implemented by the spike executor."
            )),
        }
    }
}

/// Applies the toolset's URL rules: history keywords pass, no scheme means https, and only
/// http/https are allowed (checked with a URL parser, not a string prefix).
fn normalize_url(raw: &str) -> Result<String, String> {
    if matches!(raw, "back" | "forward" | "reload") {
        return Ok(raw.to_owned());
    }
    let candidate = if raw.contains("://") || raw.contains(':') && !raw.contains('.') {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let parsed = url::Url::parse(&candidate)
        .map_err(|e| format!("Error: Navigation refused. `{raw}` is not a valid URL ({e})."))?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed.to_string()),
        _ => Err("Error: Navigation refused. Only http and https URLs are allowed.".into()),
    }
}

/// Runs a batch in order; after the first failure every later call gets `HALT_TEXT`.
fn run_batch(
    browser: &mut FakeBrowser,
    calls: &[&BetaToolUseBlock],
) -> Vec<BetaToolResultBlockParam> {
    let mut failed = false;
    let mut results = Vec::with_capacity(calls.len());
    for call in calls {
        let result = if failed {
            call.error_result(HALT_TEXT)
        } else {
            match browser.execute(call) {
                Ok(result) => result,
                Err(text) => {
                    failed = true;
                    call.error_result(text)
                }
            }
        };
        results.push(result);
    }
    results
}

/// Keeps only the last attempt when a server-side fallback happened: blocks before the last
/// `fallback` block came from the model that refused and must not be sent back.
fn drop_refused_attempt(reply: &mut BetaMessage) {
    if let Some(last) = reply.content.iter().rposition(|b| b.kind() == "fallback") {
        reply.content.drain(..last);
    }
}

fn member_call(id: &str, name: &str, input: Value) -> BetaToolUseBlockParam {
    BetaToolUseBlockParam::builder()
        .id(id)
        .name(name)
        .input(input)
        .build()
        .toolset_name("browser")
}

/// Queues Claude's side of the conversation on the mock.
fn script_mock(mock: &MockHttpClient) -> anyhow::Result<()> {
    let replies = [
        BetaMessage::mock([
            member_call("toolu_1", "navigate", json!({ "url": "example.com" })),
            member_call("toolu_2", "read_page", json!({ "filter": "interactive" })),
        ]),
        BetaMessage::mock([
            member_call(
                "toolu_3",
                "left_click",
                json!({ "target": { "type": "ref", "ref": "ref_9" } }),
            ),
            member_call("toolu_4", "read_page", json!({})),
        ]),
        BetaMessage::mock([member_call(
            "toolu_5",
            "left_click",
            json!({ "target": { "type": "ref", "ref": "ref_2" } }),
        )]),
        BetaMessage::mock("The link leads to the IANA page about example domains."),
    ];
    for reply in &replies {
        mock.push_events(stream_events(reply)?);
    }
    Ok(())
}

/// Turns a whole message into the server-sent events the streaming API would send for it:
/// text arrives as `text_delta`, tool input as one `input_json_delta`.
fn stream_events(message: &BetaMessage) -> anyhow::Result<Vec<(String, Value)>> {
    let mut whole = serde_json::to_value(message)?;
    let blocks = whole["content"].take();
    let blocks = blocks
        .as_array()
        .context("message content must be a list")?;
    let usage = whole["usage"].clone();
    let stop_reason = whole["stop_reason"].take();
    whole["content"] = json!([]);
    whole["stop_reason"] = Value::Null;

    let mut events = vec![(
        "message_start".to_owned(),
        json!({ "type": "message_start", "message": whole }),
    )];
    for (index, block) in blocks.iter().enumerate() {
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
        events.push((
            "content_block_start".to_owned(),
            json!({ "type": "content_block_start", "index": index, "content_block": start }),
        ));
        if let Some(delta) = delta {
            events.push((
                "content_block_delta".to_owned(),
                json!({ "type": "content_block_delta", "index": index, "delta": delta }),
            ));
        }
        events.push((
            "content_block_stop".to_owned(),
            json!({ "type": "content_block_stop", "index": index }),
        ));
    }
    events.push((
        "message_delta".to_owned(),
        json!({ "type": "message_delta", "delta": { "stop_reason": stop_reason, "stop_sequence": null }, "usage": usage }),
    ));
    events.push(("message_stop".to_owned(), json!({ "type": "message_stop" })));
    Ok(events)
}

/// Checks the request bodies the SDK produced against the browser-toolset contract.
fn verify(mock: &MockHttpClient) -> anyhow::Result<()> {
    let requests = mock.requests();
    ensure!(
        requests.len() == 4,
        "expected 4 requests, got {}",
        requests.len()
    );

    let first = requests[0].json();
    ensure!(first["model"] == MODEL, "model must be {MODEL}");
    ensure!(
        first["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|t| t["type"] == "browser_toolset_20260801")),
        "tools must declare browser_toolset_20260801"
    );
    ensure!(
        first.get("temperature").is_none(),
        "no sampling parameters may be sent"
    );
    ensure!(
        first.get("tool_choice").is_none(),
        "tool_choice must not force a tool"
    );
    ensure!(
        first["fallbacks"] == "default",
        "server-side fallbacks must be enabled"
    );
    ensure!(first["stream"] == true, "requests must be streamed");
    ensure!(
        first["cache_control"]["type"] == "ephemeral",
        "auto-caching must be enabled"
    );
    let beta = requests[0].header("anthropic-beta").unwrap_or_default();
    ensure!(
        beta.contains(FALLBACK_BETA),
        "missing beta header {FALLBACK_BETA}"
    );

    for (i, req) in requests.iter().enumerate().skip(1) {
        let body = req.json();
        let last = body["messages"]
            .as_array()
            .and_then(|m| m.last())
            .context("no messages")?;
        ensure!(
            last["role"] == "user",
            "request {i}: last message must be the tool results"
        );
        for block in last["content"]
            .as_array()
            .context("content must be blocks")?
        {
            ensure!(
                block["type"] == "tool_result",
                "request {i}: only tool_result blocks expected"
            );
            ensure!(
                block["toolset_name"] == "browser",
                "request {i}: toolset_name must be echoed"
            );
            if let Some(items) = block["content"].as_array() {
                let states: Vec<&Value> = items
                    .iter()
                    .filter(|b| b["type"] == "browser_state")
                    .collect();
                ensure!(
                    states.len() <= 1,
                    "request {i}: at most one browser_state per result"
                );
                for s in states {
                    ensure!(
                        block["is_error"] != true,
                        "request {i}: browser_state on an error result"
                    );
                    let active = s["tabs"]
                        .as_array()
                        .map_or(0, |t| t.iter().filter(|t| t["active"] == true).count());
                    ensure!(active == 1, "request {i}: exactly one active tab expected");
                }
            }
        }
    }

    // Turn 2 starts with a stale reference: the click fails and the read is not executed.
    let second = requests[2].json();
    let results = second["messages"]
        .as_array()
        .and_then(|m| m.last())
        .context("no messages")?["content"]
        .clone();
    ensure!(
        results[0]["is_error"] == true,
        "the stale click must be an error"
    );
    let halt = results[1]["content"].to_string();
    ensure!(
        results[1]["is_error"] == true && halt.contains(HALT_TEXT),
        "the halt rule was not applied"
    );

    // The history is append-only: every request extends the previous one.
    for pair in requests.windows(2) {
        let (a, b) = (pair[0].json(), pair[1].json());
        let (ma, mb) = (
            a["messages"].as_array().context("messages")?,
            b["messages"].as_array().context("messages")?,
        );
        ensure!(
            mb.len() > ma.len() && mb[..ma.len()] == ma[..],
            "history was edited between requests"
        );
    }
    Ok(())
}

/// Runs the agent loop against `client` and returns whether the model gave a final answer.
async fn run_agent(client: &Client, task: &str, max_turns: u32) -> anyhow::Result<bool> {
    let mut params = MessageCreateParams::new(MODEL, [BetaMessageParam::user(task)], 16000)
        .add_tool(BetaBrowserToolset20260801::new())
        .add_beta(FALLBACK_BETA)
        .fallbacks(BetaFallbacksParam::Default)
        // Top-level auto-caching: the breakpoint follows the end of the growing history.
        .cache_control(BetaCacheControl::ephemeral());

    let mut browser = FakeBrowser::new();
    for turn in 1..=max_turns {
        // Streamed, as every agent turn will be: long turns would hit the non-streaming timeout.
        let mut stream = client
            .beta()
            .messages()
            .create_stream(&params)
            .accumulate()
            .await?;
        let mut streamed_text = 0usize;
        while let Some(event) = stream.try_next().await? {
            if let Some(text) = event.text_delta() {
                streamed_text += text.len();
            }
        }
        let mut reply = stream.final_message().await?;
        let u = &reply.usage;
        println!(
            "turn {turn}: stop={:?} input={} cache_read={} cache_write={} output={} streamed_text_bytes={streamed_text}",
            reply.stop_reason,
            u.input_tokens,
            u.cache_read_input_tokens.unwrap_or(0),
            u.cache_creation_input_tokens.unwrap_or(0),
            u.output_tokens
        );
        drop_refused_attempt(&mut reply);
        reply
            .content
            .retain(|b| !matches!(b, BetaContentBlock::Text(t) if t.text.is_empty()));

        match reply.stop_reason {
            Some(BetaStopReason::ToolUse) => {
                let results = {
                    let calls: Vec<&BetaToolUseBlock> = reply.tool_uses().collect();
                    for c in &calls {
                        println!("  -> {} {}", c.name, c.input);
                    }
                    run_batch(&mut browser, &calls)
                };
                params = params
                    .add_message(reply)
                    .add_message(BetaMessageParam::user(results));
            }
            Some(BetaStopReason::PauseTurn) => params = params.add_message(reply),
            Some(BetaStopReason::EndTurn) => {
                println!("final answer: {}", reply.text());
                return Ok(true);
            }
            other => {
                println!("stopped without an answer: {other:?}");
                return Ok(false);
            }
        }
    }
    Ok(false)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let mock = MockHttpClient::new();
    let client = if args.live {
        Client::from_env()
            .context("no Claude credentials: run `ant auth login` or set ANTHROPIC_API_KEY")?
    } else {
        script_mock(&mock)?;
        mock.client()
    };

    let finished = run_agent(&client, &args.task, args.max_turns).await?;
    if !args.live {
        verify(&mock)?;
        println!("OK: request bodies follow the browser-toolset contract");
    }
    if !finished {
        bail!("no final answer within {} turns", args.max_turns);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_follow_the_toolset_rules() {
        assert_eq!(
            normalize_url("example.com").unwrap(),
            "https://example.com/"
        );
        assert_eq!(normalize_url("back").unwrap(), "back");
        assert!(normalize_url("javascript:alert(1)").is_err());
        assert!(normalize_url("file:///etc/passwd").is_err());
        assert!(normalize_url("data:text/html,hi").is_err());
        assert!(normalize_url("HTTP://Example.com").is_ok());
    }

    #[tokio::test]
    async fn mocked_round_trip_follows_the_contract() {
        let mock = MockHttpClient::new();
        script_mock(&mock).unwrap();
        let finished = run_agent(&mock.client(), "t", 6).await.unwrap();
        assert!(finished, "the scripted run ends with a final answer");
        verify(&mock).unwrap();
    }
}
