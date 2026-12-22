//! The neutral snapshot format `rp-browser` produces from CDP.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A rectangle in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !(self.width > 0.0 && self.height > 0.0)
    }

    #[must_use]
    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }

    #[must_use]
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

/// The visible part of the page.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Viewport {
    pub width: f64,
    pub height: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
}

/// One node of `Accessibility.getFullAXTree`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RawAxNode {
    pub id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub child_ids: Vec<String>,
    #[serde(default)]
    pub ignored: bool,
    pub role: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub backend_node_id: Option<i64>,
    /// Boolean/text properties such as `checked`, `disabled`, `expanded`, `focused`, `level`.
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

/// Layout and style facts about one DOM node, from `DOMSnapshot.captureSnapshot`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RawDomNode {
    pub backend_node_id: i64,
    /// Lower-case tag name (`#text` for text nodes).
    pub tag: String,
    /// Bounds in document coordinates, if the node has a layout box.
    #[serde(default)]
    pub bounds: Option<Rect>,
    #[serde(default)]
    pub display: String,
    #[serde(default)]
    pub visibility: String,
    #[serde(default = "one")]
    pub opacity: f64,
    #[serde(default)]
    pub cursor_pointer: bool,
    #[serde(default)]
    pub clickable: bool,
    #[serde(default)]
    pub input_type: Option<String>,
    #[serde(default)]
    pub autocomplete: Option<String>,
}

fn one() -> f64 {
    1.0
}

/// Everything perception needs about one tab at one moment.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RawSnapshot {
    pub url: String,
    pub title: String,
    pub viewport: Viewport,
    pub ax: Vec<RawAxNode>,
    pub dom: Vec<RawDomNode>,
    /// The iframes, with content boxes in the top page's document coordinates (like `dom`).
    #[serde(default)]
    pub frames: Vec<crate::frames::FrameBox>,
}

impl RawDomNode {
    /// Whether CSS hides the node.
    #[must_use]
    pub fn hidden_by_style(&self) -> bool {
        self.display == "none"
            || self.visibility == "hidden"
            || self.visibility == "collapse"
            || self.opacity <= 0.0
    }
}
