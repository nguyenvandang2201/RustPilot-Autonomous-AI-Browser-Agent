//! Browser actions: one meaning for both tool protocols (ADR-002).
//!
//! The Claude browser toolset and the generic JSON-schema tools both decode into
//! [`BrowserAction`]. Member names and parameter names follow `browser_toolset_20260801`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where an action points: an element reference from `read_page`/`find`, or a viewport pixel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Target {
    Ref {
        #[serde(rename = "ref")]
        reference: String,
    },
    Coordinate {
        x: i64,
        y: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFilter {
    /// Only visible interactive elements.
    Interactive,
    /// Every rendered element, including those outside the viewport.
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Every member of `browser_toolset_20260801` that RustPilot implements.
///
/// `javascript_exec`, `file_upload`, `read_console` and `read_network` are off by default in
/// the toolset and are not implemented in Phase 1; calls to them are answered with an error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "member", rename_all = "snake_case")]
pub enum BrowserAction {
    Navigate {
        url: String,
    },
    Screenshot,
    Zoom {
        region: [i64; 4],
    },
    LeftClick {
        target: Target,
        #[serde(default)]
        modifiers: Option<String>,
    },
    RightClick {
        target: Target,
        #[serde(default)]
        modifiers: Option<String>,
    },
    MiddleClick {
        target: Target,
        #[serde(default)]
        modifiers: Option<String>,
    },
    DoubleClick {
        target: Target,
        #[serde(default)]
        modifiers: Option<String>,
    },
    TripleClick {
        target: Target,
        #[serde(default)]
        modifiers: Option<String>,
    },
    Hover {
        target: Target,
    },
    LeftClickDrag {
        from: Target,
        target: Target,
    },
    LeftMouseDown {
        target: Target,
    },
    LeftMouseUp {
        target: Target,
    },
    MouseMove {
        target: Target,
    },
    Scroll {
        target: Target,
        scroll_direction: ScrollDirection,
        #[serde(default)]
        scroll_amount: Option<u32>,
    },
    ScrollTo {
        target: Target,
    },
    Type {
        text: String,
    },
    Key {
        text: String,
        #[serde(default)]
        repeat: Option<u32>,
    },
    HoldKey {
        text: String,
        duration: f64,
    },
    Wait {
        duration: f64,
    },
    ReadPage {
        #[serde(default)]
        filter: Option<ReadFilter>,
        #[serde(default)]
        depth: Option<u32>,
        #[serde(default, rename = "ref")]
        reference: Option<String>,
    },
    Find {
        query: String,
    },
    GetPageText,
    FormInput {
        target: Target,
        value: Value,
    },
    NewTab,
    ListTabs,
    SwitchTab {
        tab_id: String,
    },
    CloseTab {
        tab_id: String,
    },
}

/// Every member of `browser_toolset_20260801` that RustPilot implements.
pub const MEMBERS: &[&str] = &[
    "navigate",
    "screenshot",
    "zoom",
    "left_click",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "hover",
    "left_click_drag",
    "left_mouse_down",
    "left_mouse_up",
    "mouse_move",
    "scroll",
    "scroll_to",
    "type",
    "key",
    "hold_key",
    "wait",
    "read_page",
    "find",
    "get_page_text",
    "form_input",
    "new_tab",
    "list_tabs",
    "switch_tab",
    "close_tab",
];

/// Members that the toolset declares but RustPilot leaves disabled.
pub const DISABLED_MEMBERS: &[&str] = &[
    "javascript_exec",
    "file_upload",
    "read_console",
    "read_network",
];

/// A decoded call: the action plus the tab it addresses (`None` = the active tab).
#[derive(Debug, Clone, PartialEq)]
pub struct Invocation {
    pub action: BrowserAction,
    pub tab_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("unknown browser tool `{0}`")]
    UnknownMember(String),
    #[error("the `{0}` tool is disabled in this RustPilot session")]
    Disabled(String),
    #[error("invalid input for `{member}`: {message}")]
    InvalidInput { member: String, message: String },
}

impl Invocation {
    /// Decodes a member call: `name` is the member, `input` its JSON parameters.
    pub fn parse(name: &str, input: &Value) -> Result<Self, ParseError> {
        if DISABLED_MEMBERS.contains(&name) {
            return Err(ParseError::Disabled(name.to_owned()));
        }
        let mut object = match input {
            Value::Object(map) => map.clone(),
            Value::Null => serde_json::Map::new(),
            _ => {
                return Err(ParseError::InvalidInput {
                    member: name.to_owned(),
                    message: "input must be a JSON object".to_owned(),
                });
            }
        };
        // `switch_tab` / `close_tab` keep `tab_id` as their own parameter.
        let tab_id = if matches!(name, "switch_tab" | "close_tab") {
            None
        } else {
            match object.remove("tab_id") {
                Some(Value::String(s)) => Some(s),
                Some(Value::Null) | None => None,
                Some(_) => {
                    return Err(ParseError::InvalidInput {
                        member: name.to_owned(),
                        message: "`tab_id` must be a string".to_owned(),
                    });
                }
            }
        };
        object.insert("member".to_owned(), Value::String(name.to_owned()));
        match serde_json::from_value::<BrowserAction>(Value::Object(object)) {
            Ok(action) => Ok(Self { action, tab_id }),
            Err(e) if e.to_string().starts_with("unknown variant") => {
                Err(ParseError::UnknownMember(name.to_owned()))
            }
            Err(e) => Err(ParseError::InvalidInput {
                member: name.to_owned(),
                message: e.to_string(),
            }),
        }
    }
}

impl BrowserAction {
    /// The toolset member name of this action.
    #[must_use]
    pub fn member(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "navigate",
            Self::Screenshot => "screenshot",
            Self::Zoom { .. } => "zoom",
            Self::LeftClick { .. } => "left_click",
            Self::RightClick { .. } => "right_click",
            Self::MiddleClick { .. } => "middle_click",
            Self::DoubleClick { .. } => "double_click",
            Self::TripleClick { .. } => "triple_click",
            Self::Hover { .. } => "hover",
            Self::LeftClickDrag { .. } => "left_click_drag",
            Self::LeftMouseDown { .. } => "left_mouse_down",
            Self::LeftMouseUp { .. } => "left_mouse_up",
            Self::MouseMove { .. } => "mouse_move",
            Self::Scroll { .. } => "scroll",
            Self::ScrollTo { .. } => "scroll_to",
            Self::Type { .. } => "type",
            Self::Key { .. } => "key",
            Self::HoldKey { .. } => "hold_key",
            Self::Wait { .. } => "wait",
            Self::ReadPage { .. } => "read_page",
            Self::Find { .. } => "find",
            Self::GetPageText => "get_page_text",
            Self::FormInput { .. } => "form_input",
            Self::NewTab => "new_tab",
            Self::ListTabs => "list_tabs",
            Self::SwitchTab { .. } => "switch_tab",
            Self::CloseTab { .. } => "close_tab",
        }
    }

    /// Applies `f` to every coordinate the action holds (targets and the zoom region), for
    /// screenshots that were scaled down: the model answers in image pixels.
    pub fn map_coordinates(&mut self, f: impl Fn(i64, i64) -> (i64, i64)) {
        let point = |t: &mut Target| {
            if let Target::Coordinate { x, y } = t {
                (*x, *y) = f(*x, *y);
            }
        };
        match self {
            Self::LeftClick { target, .. }
            | Self::RightClick { target, .. }
            | Self::MiddleClick { target, .. }
            | Self::DoubleClick { target, .. }
            | Self::TripleClick { target, .. }
            | Self::Hover { target }
            | Self::LeftMouseDown { target }
            | Self::LeftMouseUp { target }
            | Self::MouseMove { target }
            | Self::Scroll { target, .. }
            | Self::ScrollTo { target }
            | Self::FormInput { target, .. } => point(target),
            Self::LeftClickDrag { from, target } => {
                point(from);
                point(target);
            }
            Self::Zoom { region } => {
                let (x0, y0) = f(region[0], region[1]);
                let (x1, y1) = f(region[2], region[3]);
                *region = [x0, y0, x1, y1];
            }
            _ => {}
        }
    }

    /// Whether the action can change the page (and so needs auto-wait and a policy check).
    #[must_use]
    pub fn mutates_page(&self) -> bool {
        !matches!(
            self,
            Self::Screenshot
                | Self::Zoom { .. }
                | Self::ReadPage { .. }
                | Self::Find { .. }
                | Self::GetPageText
                | Self::ListTabs
                | Self::Wait { .. }
                | Self::Hover { .. }
                | Self::MouseMove { .. }
                | Self::ScrollTo { .. }
                | Self::Scroll { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn coordinates_can_be_rescaled() {
        let mut a = BrowserAction::LeftClickDrag {
            from: Target::Coordinate { x: 10, y: 20 },
            target: Target::Ref {
                reference: "ref_1".into(),
            },
        };
        a.map_coordinates(|x, y| (x * 2, y * 3));
        assert_eq!(
            a,
            BrowserAction::LeftClickDrag {
                from: Target::Coordinate { x: 20, y: 60 },
                target: Target::Ref {
                    reference: "ref_1".into()
                },
            }
        );
        let mut z = BrowserAction::Zoom {
            region: [1, 2, 3, 4],
        };
        z.map_coordinates(|x, y| (x + 1, y + 1));
        assert_eq!(
            z,
            BrowserAction::Zoom {
                region: [2, 3, 4, 5]
            }
        );
    }

    #[test]
    fn every_listed_member_is_known() {
        assert_eq!(MEMBERS.len(), 27);
        for name in MEMBERS {
            let r = Invocation::parse(name, &serde_json::json!({}));
            assert!(!matches!(r, Err(ParseError::UnknownMember(_))), "{name}");
            if let Ok(inv) = r {
                assert_eq!(inv.action.member(), *name);
            }
        }
    }

    #[test]
    fn decodes_members_with_their_parameters() {
        let inv = Invocation::parse(
            "left_click",
            &json!({"target": {"type": "ref", "ref": "ref_3"}, "tab_id": "tab-2"}),
        )
        .unwrap();
        assert_eq!(inv.tab_id.as_deref(), Some("tab-2"));
        assert_eq!(
            inv.action,
            BrowserAction::LeftClick {
                target: Target::Ref {
                    reference: "ref_3".into()
                },
                modifiers: None
            }
        );

        let inv = Invocation::parse("scroll", &json!({"target": {"type": "coordinate", "x": 640, "y": 400}, "scroll_direction": "down"}))
            .unwrap();
        assert!(matches!(
            inv.action,
            BrowserAction::Scroll {
                scroll_direction: ScrollDirection::Down,
                scroll_amount: None,
                ..
            }
        ));

        let inv = Invocation::parse(
            "read_page",
            &json!({"filter": "interactive", "ref": "ref_9"}),
        )
        .unwrap();
        assert_eq!(
            inv.action,
            BrowserAction::ReadPage {
                filter: Some(ReadFilter::Interactive),
                depth: None,
                reference: Some("ref_9".into())
            }
        );

        assert_eq!(
            Invocation::parse("new_tab", &json!({})).unwrap().action,
            BrowserAction::NewTab
        );
        assert_eq!(
            Invocation::parse("get_page_text", &Value::Null)
                .unwrap()
                .action,
            BrowserAction::GetPageText
        );
    }

    #[test]
    fn switch_tab_keeps_its_tab_id() {
        let inv = Invocation::parse("switch_tab", &json!({"tab_id": "tab-4"})).unwrap();
        assert_eq!(
            inv.action,
            BrowserAction::SwitchTab {
                tab_id: "tab-4".into()
            }
        );
        assert_eq!(inv.tab_id, None);
    }

    #[test]
    fn rejects_unknown_disabled_and_malformed_calls() {
        assert_eq!(
            Invocation::parse("teleport", &json!({})),
            Err(ParseError::UnknownMember("teleport".into()))
        );
        assert_eq!(
            Invocation::parse("javascript_exec", &json!({"text": "1"})),
            Err(ParseError::Disabled("javascript_exec".into()))
        );
        assert!(matches!(
            Invocation::parse("navigate", &json!({})),
            Err(ParseError::InvalidInput { .. })
        ));
        assert!(matches!(
            Invocation::parse("navigate", &json!("x")),
            Err(ParseError::InvalidInput { .. })
        ));
    }

    #[test]
    fn member_names_round_trip() {
        for (name, input) in [
            ("navigate", json!({"url": "https://example.com"})),
            ("zoom", json!({"region": [0, 0, 10, 10]})),
            ("type", json!({"text": "xin chào"})),
            ("key", json!({"text": "ctrl+a", "repeat": 2})),
            (
                "form_input",
                json!({"target": {"type": "ref", "ref": "ref_1"}, "value": true}),
            ),
            ("close_tab", json!({"tab_id": "tab-1"})),
        ] {
            assert_eq!(
                Invocation::parse(name, &input).unwrap().action.member(),
                name
            );
        }
    }
}
