//! Tool definitions: RustPilot's own tools, and the browser members as plain JSON-Schema
//! functions for providers without the browser toolset.

use serde_json::{Value, json};

use crate::types::CustomTool;

/// The `ask_human` tool: the agent asks the user a question and waits for the answer.
#[must_use]
pub fn ask_human() -> CustomTool {
    CustomTool {
        name: "ask_human".into(),
        description: "Ask the user a question and wait for the answer. Use it only when the task \
                      cannot go on without information or a decision that only the user has \
                      (a missing detail, a choice between options, a login or captcha that needs a person)."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "question": { "type": "string", "description": "One clear question for the user." }
            },
            "required": ["question"],
            "additionalProperties": false
        }),
    }
}

fn target(desc: &str) -> Value {
    json!({
        "description": desc,
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "type": { "const": "ref" },
                    "ref": { "type": "string", "description": "An element reference such as ref_3 from read_page or find." }
                },
                "required": ["type", "ref"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "type": { "const": "coordinate" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" }
                },
                "required": ["type", "x", "y"],
                "additionalProperties": false
            }
        ]
    })
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn click(name: &str, what: &str) -> CustomTool {
    tool(
        name,
        what,
        object(
            json!({
                "target": target("The element to click."),
                "modifiers": { "type": "string", "description": "Keys held during the click, e.g. \"ctrl\" or \"shift+ctrl\"." }
            }),
            &["target"],
        ),
    )
}

fn tool(name: &str, description: &str, schema: Value) -> CustomTool {
    CustomTool {
        name: name.into(),
        description: description.into(),
        input_schema: schema,
    }
}

/// The browser members enabled by default, as functions. Names and inputs match the toolset,
/// so the same executor runs both. Every member also takes an optional `tab_id`.
#[must_use]
pub fn browser_functions() -> Vec<CustomTool> {
    let mut tools = vec![
        tool(
            "navigate",
            "Go to a URL in the active tab, or \"back\", \"forward\" or \"reload\".",
            object(json!({ "url": { "type": "string" } }), &["url"]),
        ),
        tool(
            "screenshot",
            "Take a screenshot of the visible part of the page.",
            object(json!({}), &[]),
        ),
        tool(
            "zoom",
            "Screenshot of a region [x0, y0, x1, y1] of the viewport, enlarged.",
            object(
                json!({ "region": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4 } }),
                &["region"],
            ),
        ),
        click("left_click", "Click an element."),
        click("right_click", "Right-click an element."),
        click("middle_click", "Middle-click an element."),
        click("double_click", "Double-click an element."),
        click(
            "triple_click",
            "Triple-click an element (selects a paragraph or a field's text).",
        ),
        tool(
            "hover",
            "Move the mouse over an element.",
            object(json!({ "target": target("The element.") }), &["target"]),
        ),
        tool(
            "left_click_drag",
            "Drag from one element or point to another.",
            object(
                json!({ "from": target("Where the drag starts."), "target": target("Where it ends.") }),
                &["from", "target"],
            ),
        ),
        tool(
            "left_mouse_down",
            "Press the left mouse button at an element.",
            object(json!({ "target": target("The element.") }), &["target"]),
        ),
        tool(
            "left_mouse_up",
            "Release the left mouse button at an element.",
            object(json!({ "target": target("The element.") }), &["target"]),
        ),
        tool(
            "mouse_move",
            "Move the mouse to an element or point.",
            object(json!({ "target": target("The element.") }), &["target"]),
        ),
        tool(
            "scroll",
            "Scroll at an element or point.",
            object(
                json!({
                    "target": target("Where to scroll."),
                    "scroll_direction": { "enum": ["up", "down", "left", "right"] },
                    "scroll_amount": { "type": "integer", "minimum": 1, "maximum": 10 }
                }),
                &["target", "scroll_direction"],
            ),
        ),
        tool(
            "scroll_to",
            "Scroll an element into view.",
            object(
                json!({ "target": target("The element (a ref).") }),
                &["target"],
            ),
        ),
        tool(
            "type",
            "Type text into the focused element.",
            object(json!({ "text": { "type": "string" } }), &["text"]),
        ),
        tool(
            "key",
            "Press keys: \"Enter\", \"ctrl+a\", or several separated by spaces.",
            object(
                json!({
                    "text": { "type": "string" },
                    "repeat": { "type": "integer", "minimum": 1, "maximum": 100 }
                }),
                &["text"],
            ),
        ),
        tool(
            "hold_key",
            "Hold a key down for some seconds.",
            object(
                json!({ "text": { "type": "string" }, "duration": { "type": "number", "minimum": 0, "maximum": 30 } }),
                &["text", "duration"],
            ),
        ),
        tool(
            "wait",
            "Wait some seconds.",
            object(
                json!({ "duration": { "type": "number", "minimum": 0, "maximum": 30 } }),
                &["duration"],
            ),
        ),
        tool(
            "read_page",
            "Read the page as an accessibility tree with element references (ref_N).",
            object(
                json!({
                    "filter": { "enum": ["interactive", "all"], "description": "Leave out for the visible part of the page." },
                    "depth": { "type": "integer", "minimum": 1 },
                    "ref": { "type": "string", "description": "Read only this element and what is inside it." }
                }),
                &[],
            ),
        ),
        tool(
            "find",
            "Find elements by a description in natural language.",
            object(json!({ "query": { "type": "string" } }), &["query"]),
        ),
        tool(
            "get_page_text",
            "The text of the page.",
            object(json!({}), &[]),
        ),
        tool(
            "form_input",
            "Set the value of a form field: text, a select option, a checkbox (true/false).",
            object(
                json!({ "target": target("The field."), "value": { "type": ["string", "boolean", "number"] } }),
                &["target", "value"],
            ),
        ),
        tool("new_tab", "Open a new tab.", object(json!({}), &[])),
        tool("list_tabs", "List the open tabs.", object(json!({}), &[])),
        tool(
            "switch_tab",
            "Make a tab the active one.",
            object(json!({ "tab_id": { "type": "string" } }), &["tab_id"]),
        ),
        tool(
            "close_tab",
            "Close a tab.",
            object(json!({ "tab_id": { "type": "string" } }), &["tab_id"]),
        ),
    ];
    for t in &mut tools {
        if !matches!(t.name.as_str(), "switch_tab" | "close_tab")
            && let Some(props) = t.input_schema["properties"].as_object_mut()
        {
            props.insert(
                "tab_id".into(),
                json!({ "type": "string", "description": "Act on this tab instead of the active one." }),
            );
        }
    }
    tools
}

/// Whether `name` is a browser member.
#[must_use]
pub fn is_browser_member(name: &str) -> bool {
    rp_core::action::MEMBERS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_cover_every_enabled_member() {
        let names: Vec<String> = browser_functions().into_iter().map(|t| t.name).collect();
        for m in rp_core::action::MEMBERS {
            if !rp_core::action::DISABLED_MEMBERS.contains(m) {
                assert!(names.iter().any(|n| n == m), "missing {m}");
            }
        }
        assert_eq!(names.len(), 27);
    }
}
