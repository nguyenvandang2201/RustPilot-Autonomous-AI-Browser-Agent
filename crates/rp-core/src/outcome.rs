//! Tool calls and their results, independent of any LLM provider.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One tool call from the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
    /// `Some("browser")` for members of the browser toolset, `None` for RustPilot's own tools.
    pub toolset: Option<String>,
}

/// A content block of a tool result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    /// Base64 image data.
    Image {
        media_type: String,
        data: String,
        width: u32,
        height: u32,
    },
}

/// One open tab as reported to the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabEntry {
    pub tab_id: String,
    pub title: String,
    pub url: String,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StateChange {
    TabOpened { tab_id: String },
    DownloadStarted { download_id: String, url: String },
}

/// The `browser_state` block: the full tab inventory after a call.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BrowserState {
    pub tabs: Vec<TabEntry>,
    pub state_changes: Vec<StateChange>,
}

/// The result of one tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutcome {
    pub call_id: String,
    pub toolset: Option<String>,
    pub is_error: bool,
    pub content: Vec<ContentBlock>,
    /// Never set on an error result (toolset rule).
    pub browser_state: Option<BrowserState>,
}

/// The exact text the toolset requires for calls skipped after an earlier failure.
pub const HALT_TEXT: &str = "Not executed: an earlier action in this turn failed.";

impl ToolOutcome {
    #[must_use]
    pub fn text(call: &ToolCall, text: impl Into<String>) -> Self {
        Self {
            call_id: call.id.clone(),
            toolset: call.toolset.clone(),
            is_error: false,
            content: vec![ContentBlock::Text { text: text.into() }],
            browser_state: None,
        }
    }

    #[must_use]
    pub fn error(call: &ToolCall, text: impl Into<String>) -> Self {
        Self {
            call_id: call.id.clone(),
            toolset: call.toolset.clone(),
            is_error: true,
            content: vec![ContentBlock::Text { text: text.into() }],
            browser_state: None,
        }
    }

    #[must_use]
    pub fn not_executed(call: &ToolCall) -> Self {
        Self::error(call, HALT_TEXT)
    }

    /// The text blocks joined, for logs and for providers without rich results.
    #[must_use]
    pub fn joined_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                ContentBlock::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call() -> ToolCall {
        ToolCall {
            id: "toolu_1".into(),
            name: "left_click".into(),
            input: json!({}),
            toolset: Some("browser".into()),
        }
    }

    #[test]
    fn results_echo_the_call() {
        let ok = ToolOutcome::text(&call(), "done");
        assert_eq!(ok.call_id, "toolu_1");
        assert_eq!(ok.toolset.as_deref(), Some("browser"));
        assert!(!ok.is_error);

        let skipped = ToolOutcome::not_executed(&call());
        assert!(skipped.is_error);
        assert_eq!(skipped.joined_text(), HALT_TEXT);
        assert_eq!(
            skipped.browser_state, None,
            "errors never carry browser_state"
        );
    }

    #[test]
    fn joined_text_leaves_images_out() {
        let mut o = ToolOutcome::text(&call(), "a");
        o.content.push(ContentBlock::Image {
            media_type: "image/jpeg".into(),
            data: "AAAA".into(),
            width: 1,
            height: 1,
        });
        o.content.push(ContentBlock::Text { text: "b".into() });
        assert_eq!(o.joined_text(), "a\nb");
    }
}
