//! Merging the AX tree with DOM layout into a flat, ordered list of page elements.

use std::collections::HashMap;

use rp_core::ElementInfo;

use crate::raw::{RawAxNode, RawDomNode, RawSnapshot, Rect, Viewport};

/// Roles the agent can act on.
pub const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "checkbox",
    "combobox",
    "link",
    "listbox",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "radio",
    "searchbox",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "textbox",
    "treeitem",
];

/// Containers shown even without a name, because their structure matters to the agent.
const STRUCTURAL_ROLES: &[&str] = &[
    "alertdialog",
    "banner",
    "cell",
    "columnheader",
    "contentinfo",
    "dialog",
    "form",
    "main",
    "navigation",
    "row",
    "rowheader",
    "search",
    "table",
    "tablist",
];

/// Roles that only wrap other content.
const NOISE_ROLES: &[&str] = &[
    "generic",
    "none",
    "presentation",
    "InlineTextBox",
    "LineBreak",
    "RootWebArea",
    "WebArea",
    "ignored",
];

const TEXT_ROLES: &[&str] = &["StaticText", "text"];

/// One element of the page as the agent sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub backend_node_id: Option<i64>,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub states: Vec<String>,
    /// Number of shown ancestors.
    pub depth: u32,
    pub is_text: bool,
    pub interactive: bool,
    pub rendered: bool,
    pub in_viewport: bool,
    /// Bounds in viewport coordinates.
    pub rect: Option<Rect>,
    pub info: ElementInfo,
}

/// A tab's elements in document order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PageTree {
    pub url: String,
    pub title: String,
    pub viewport: Viewport,
    pub elements: Vec<Element>,
}

struct Frame<'a> {
    node: &'a RawAxNode,
    depth: u32,
    /// Name of the nearest shown ancestor, to drop text that repeats it.
    parent_name: String,
    parent_rendered: bool,
    parent_in_viewport: bool,
    parent_rect: Option<Rect>,
    inside_interactive: bool,
    hidden_ancestor: bool,
}

impl PageTree {
    /// Builds the element list from a raw snapshot.
    #[must_use]
    pub fn build(snapshot: &RawSnapshot) -> Self {
        let by_id: HashMap<&str, &RawAxNode> =
            snapshot.ax.iter().map(|n| (n.id.as_str(), n)).collect();
        let dom: HashMap<i64, &RawDomNode> = snapshot
            .dom
            .iter()
            .map(|n| (n.backend_node_id, n))
            .collect();
        let vp = snapshot.viewport;
        let screen = Rect {
            x: 0.0,
            y: 0.0,
            width: vp.width,
            height: vp.height,
        };

        let roots: Vec<&RawAxNode> = snapshot
            .ax
            .iter()
            .filter(|n| {
                n.parent_id
                    .as_deref()
                    .is_none_or(|p| !by_id.contains_key(p))
            })
            .collect();

        let mut elements = Vec::new();
        let mut stack: Vec<Frame<'_>> = roots
            .into_iter()
            .rev()
            .map(|node| Frame {
                node,
                depth: 0,
                parent_name: String::new(),
                parent_rendered: true,
                parent_in_viewport: true,
                parent_rect: None,
                inside_interactive: false,
                hidden_ancestor: false,
            })
            .collect();
        // Guards against cycles in malformed input.
        let mut visited = std::collections::HashSet::new();

        while let Some(f) = stack.pop() {
            if !visited.insert(f.node.id.as_str()) {
                continue;
            }
            let node = f.node;
            let dom_node = node.backend_node_id.and_then(|id| dom.get(&id).copied());

            let hidden_here = dom_node.is_some_and(|d| d.hidden_by_style() || d.opacity <= 0.0);
            let hidden = f.hidden_ancestor || hidden_here;
            let layout = dom_node.and_then(|d| d.bounds);
            let rect = layout.map(|b| Rect {
                x: b.x - vp.scroll_x,
                y: b.y - vp.scroll_y,
                ..b
            });
            let (rendered, in_viewport, rect) = match rect {
                Some(r) => {
                    let visible = !hidden && r.width > 1.0 && r.height > 1.0;
                    (visible, visible && r.intersects(&screen), Some(r))
                }
                None => (
                    !hidden && f.parent_rendered,
                    !hidden && f.parent_in_viewport,
                    f.parent_rect,
                ),
            };

            // A box of at most 1x1 px (the "visually hidden" pattern) hides what is inside it.
            // A box that is thin in only one direction is often an overflowing wrapper.
            let clips_away = !hidden
                && layout.is_some_and(|b| b.width <= 1.0 && b.height <= 1.0)
                && dom_node.is_some_and(|d| d.tag != "#text");
            let role = node.role.as_str();
            let name = node.name.trim().to_owned();
            let is_text = TEXT_ROLES.contains(&role);
            let interactive_role = INTERACTIVE_ROLES.contains(&role);
            let clickable = !interactive_role
                && !is_text
                && !f.inside_interactive
                && !name.is_empty()
                && dom_node
                    .is_some_and(|d| d.clickable && !matches!(d.tag.as_str(), "html" | "body"));
            let interactive = (interactive_role || clickable) && !is_disabled(node);

            let show = if node.ignored {
                false
            } else if is_text {
                !name.is_empty() && !f.parent_name.contains(&name)
            } else if interactive_role || clickable {
                true
            } else if NOISE_ROLES.contains(&role) {
                false
            } else {
                !name.is_empty() || STRUCTURAL_ROLES.contains(&role)
            };

            if show {
                elements.push(Element {
                    backend_node_id: node.backend_node_id,
                    role: if clickable {
                        "clickable".to_owned()
                    } else {
                        role.to_owned()
                    },
                    name: name.clone(),
                    value: node
                        .value
                        .clone()
                        .filter(|v| !v.is_empty() || takes_value(role)),
                    states: states(node),
                    depth: f.depth,
                    is_text,
                    interactive,
                    rendered,
                    in_viewport,
                    rect,
                    info: ElementInfo {
                        role: role.to_owned(),
                        name: name.clone(),
                        tag: dom_node.map(|d| d.tag.clone()).unwrap_or_default(),
                        input_type: dom_node.and_then(|d| d.input_type.clone()),
                        autocomplete: dom_node.and_then(|d| d.autocomplete.clone()),
                        ..ElementInfo::default()
                    },
                });
            }
            if is_text {
                // Text nodes only hold inline boxes below them.
                continue;
            }

            let child_depth = if show { f.depth + 1 } else { f.depth };
            let parent_name = if show && !name.is_empty() {
                name
            } else {
                f.parent_name.clone()
            };
            for child in node
                .child_ids
                .iter()
                .rev()
                .filter_map(|c| by_id.get(c.as_str()))
            {
                stack.push(Frame {
                    node: child,
                    depth: child_depth,
                    parent_name: parent_name.clone(),
                    parent_rendered: rendered,
                    parent_in_viewport: in_viewport,
                    parent_rect: rect,
                    inside_interactive: f.inside_interactive || interactive_role || clickable,
                    hidden_ancestor: hidden || clips_away,
                });
            }
        }

        Self {
            url: snapshot.url.clone(),
            title: snapshot.title.clone(),
            viewport: vp,
            elements,
        }
    }
}

fn is_disabled(node: &RawAxNode) -> bool {
    node.properties.get("disabled").is_some_and(|v| v == "true")
}

fn takes_value(role: &str) -> bool {
    matches!(
        role,
        "textbox" | "searchbox" | "combobox" | "spinbutton" | "slider"
    )
}

fn states(node: &RawAxNode) -> Vec<String> {
    let p = &node.properties;
    let flag = |k: &str| p.get(k).is_some_and(|v| v == "true");
    let mut out = Vec::new();
    match p.get("checked").map(String::as_str) {
        Some("true") => out.push("checked".to_owned()),
        Some("mixed") => out.push("mixed".to_owned()),
        Some("false") => out.push("unchecked".to_owned()),
        _ => {}
    }
    for key in ["selected", "disabled", "required", "focused", "invalid"] {
        if flag(key) {
            out.push(key.to_owned());
        }
    }
    match p.get("expanded").map(String::as_str) {
        Some("true") => out.push("expanded".to_owned()),
        Some("false") => out.push("collapsed".to_owned()),
        _ => {}
    }
    if let Some(level) = p.get("level") {
        out.push(format!("level={level}"));
    }
    out
}
