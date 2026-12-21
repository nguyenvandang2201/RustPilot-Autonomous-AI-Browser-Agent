//! CDP snapshots → [`RawSnapshot`].
//!
//! CDP responses are read through their JSON form, which follows the protocol documentation,
//! so this file does not depend on how the generated Rust types wrap indices and strings.

use std::collections::BTreeMap;
use std::time::Instant;

use chromey::cdp::browser_protocol::accessibility::GetFullAxTreeParams;
use chromey::cdp::browser_protocol::dom_snapshot::CaptureSnapshotParams;
use chromey::cdp::browser_protocol::page::GetLayoutMetricsParams;
use chromey::types::MethodId;
use chromey::{Command, Method, Page};
use rp_perception::{RawAxNode, RawDomNode, RawSnapshot, Rect, Viewport};
use serde::Serialize;
use serde_json::Value;

use crate::error::BrowserError;

const STYLES: [&str; 4] = ["display", "visibility", "opacity", "cursor"];

/// A CDP command whose answer is kept as JSON.
///
/// The AX tree and the DOM snapshot are the largest answers we ask for; skipping the
/// generated types saves about a quarter of the time on a page of 5,000 nodes.
#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
struct Json<C>(C);

impl<C: Method> Method for Json<C> {
    fn identifier(&self) -> MethodId {
        self.0.identifier()
    }
}

impl<C: Method + Serialize> Command for Json<C> {
    type Response = Value;
}

fn snapshot_params() -> CaptureSnapshotParams {
    CaptureSnapshotParams::new(STYLES.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
}

/// Captures the AX tree, the DOM snapshot and the layout metrics of a tab, concurrently.
pub(crate) async fn snapshot(page: &Page) -> Result<RawSnapshot, BrowserError> {
    let start = Instant::now();
    let (ax, dom, metrics, url, title) = tokio::join!(
        page.execute(Json(GetFullAxTreeParams::default())),
        page.execute(Json(snapshot_params())),
        page.execute(Json(GetLayoutMetricsParams::default())),
        page.url(),
        page.get_title(),
    );
    let (ax, dom, metrics) = (ax?.result, dom?.result, metrics?.result);
    let cdp = start.elapsed();
    let snapshot = RawSnapshot {
        url: url.ok().flatten().unwrap_or_default(),
        title: title.ok().flatten().unwrap_or_default(),
        viewport: viewport(&metrics),
        ax: ax_nodes(&ax["nodes"]),
        dom: dom_nodes(&dom),
    };
    tracing::debug!(
        ax_nodes = snapshot.ax.len(),
        dom_nodes = snapshot.dom.len(),
        cdp_ms = cdp.as_millis(),
        total_ms = start.elapsed().as_millis(),
        "captured the page"
    );
    Ok(snapshot)
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn viewport(m: &Value) -> Viewport {
    let v = &m["cssVisualViewport"];
    let l = &m["cssLayoutViewport"];
    Viewport {
        width: if v["clientWidth"].is_number() {
            f(&v["clientWidth"])
        } else {
            f(&l["clientWidth"])
        },
        height: if v["clientHeight"].is_number() {
            f(&v["clientHeight"])
        } else {
            f(&l["clientHeight"])
        },
        scroll_x: if v["pageX"].is_number() {
            f(&v["pageX"])
        } else {
            f(&l["pageX"])
        },
        scroll_y: if v["pageY"].is_number() {
            f(&v["pageY"])
        } else {
            f(&l["pageY"])
        },
    }
}

fn ax_text(v: &Value) -> String {
    match &v["value"] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn ax_nodes(nodes: &Value) -> Vec<RawAxNode> {
    let Some(list) = nodes.as_array() else {
        return Vec::new();
    };
    list.iter()
        .map(|n| {
            let mut properties = BTreeMap::new();
            for p in n["properties"].as_array().into_iter().flatten() {
                if let Some(name) = p["name"].as_str() {
                    properties.insert(name.to_owned(), ax_text(&p["value"]));
                }
            }
            RawAxNode {
                id: n["nodeId"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| n["nodeId"].to_string()),
                parent_id: n["parentId"].as_str().map(str::to_owned),
                child_ids: n["childIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.as_str().map(str::to_owned))
                    .collect(),
                ignored: n["ignored"].as_bool().unwrap_or(false),
                role: ax_text(&n["role"]),
                name: ax_text(&n["name"]),
                value: n.get("value").filter(|v| !v.is_null()).map(ax_text),
                backend_node_id: n["backendDOMNodeId"].as_i64(),
                properties,
            }
        })
        .collect()
}

fn dom_nodes(snap: &Value) -> Vec<RawDomNode> {
    let strings: Vec<&str> = snap["strings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| s.as_str().unwrap_or(""))
        .collect();
    let s = |v: &Value| {
        v.as_i64()
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| strings.get(i).copied())
            .unwrap_or("")
    };
    // Only the main document; iframes come in Phase 3.
    let Some(doc) = snap["documents"].as_array().and_then(|d| d.first()) else {
        return Vec::new();
    };
    let nodes = &doc["nodes"];
    let names = nodes["nodeName"].as_array().cloned().unwrap_or_default();
    let backend = nodes["backendNodeId"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let attrs = nodes["attributes"].as_array().cloned().unwrap_or_default();
    let clickable: std::collections::HashSet<i64> = nodes["isClickable"]["index"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_i64)
        .collect();

    let mut out: Vec<RawDomNode> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut node = RawDomNode {
                backend_node_id: backend.get(i).and_then(Value::as_i64).unwrap_or(-1),
                tag: s(name).to_ascii_lowercase(),
                opacity: 1.0,
                clickable: clickable.contains(&(i as i64)),
                ..RawDomNode::default()
            };
            if let Some(a) = attrs.get(i).and_then(Value::as_array) {
                for pair in a.chunks(2) {
                    if let [k, v] = pair {
                        match s(k) {
                            "type" => node.input_type = Some(s(v).to_ascii_lowercase()),
                            "autocomplete" => node.autocomplete = Some(s(v).to_ascii_lowercase()),
                            _ => {}
                        }
                    }
                }
            }
            node
        })
        .collect();

    let layout = &doc["layout"];
    let idx = layout["nodeIndex"].as_array().cloned().unwrap_or_default();
    let bounds = layout["bounds"].as_array().cloned().unwrap_or_default();
    let styles = layout["styles"].as_array().cloned().unwrap_or_default();
    for (k, node_index) in idx.iter().enumerate() {
        let Some(node) = node_index.as_u64().and_then(|n| out.get_mut(n as usize)) else {
            continue;
        };
        if let Some([x, y, w, h]) = bounds
            .get(k)
            .and_then(Value::as_array)
            .and_then(|b| <&[Value; 4]>::try_from(b.as_slice()).ok())
        {
            node.bounds = Some(Rect {
                x: f(x),
                y: f(y),
                width: f(w),
                height: f(h),
            });
        }
        if let Some(st) = styles.get(k).and_then(Value::as_array) {
            node.display = st.first().map(s).unwrap_or("").to_owned();
            node.visibility = st.get(1).map(s).unwrap_or("").to_owned();
            node.opacity = st.get(2).map(s).and_then(|o| o.parse().ok()).unwrap_or(1.0);
            node.cursor_pointer = st.get(3).map(s) == Some("pointer");
        }
    }
    out.retain(|n| n.backend_node_id >= 0);
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_cdp_json() {
        let ax = json!([
            {"nodeId": "1", "ignored": false, "role": {"type": "role", "value": "RootWebArea"}, "name": {"type": "computedString", "value": "Lab"}, "childIds": ["2"], "backendDOMNodeId": 1},
            {"nodeId": "2", "parentId": "1", "ignored": false, "role": {"type": "role", "value": "checkbox"}, "name": {"value": "Đồng ý"},
             "properties": [{"name": "checked", "value": {"type": "tristate", "value": "false"}}, {"name": "focusable", "value": {"type": "booleanOrUndefined", "value": true}}],
             "backendDOMNodeId": 7}
        ]);
        let nodes = ax_nodes(&ax);
        assert_eq!(nodes[1].role, "checkbox");
        assert_eq!(nodes[1].properties["checked"], "false");
        assert_eq!(nodes[1].properties["focusable"], "true");
        assert_eq!(nodes[1].parent_id.as_deref(), Some("1"));

        let dom = json!({
            "strings": ["HTML", "INPUT", "type", "checkbox", "block", "visible", "1", "pointer", "0"],
            "documents": [{
                "nodes": {"nodeName": [0, 1], "backendNodeId": [1, 7], "attributes": [[], [2, 3]], "isClickable": {"index": [1]}},
                "layout": {"nodeIndex": [0, 1], "bounds": [[0, 0, 1280, 800], [10, 20, 13, 13]], "styles": [[4, 5, 6, 8], [4, 5, 8, 7]]}
            }]
        });
        let d = dom_nodes(&dom);
        assert_eq!(d[1].tag, "input");
        assert_eq!(d[1].input_type.as_deref(), Some("checkbox"));
        assert!(d[1].clickable && d[1].cursor_pointer);
        assert_eq!(d[1].opacity, 0.0);
        assert_eq!(
            d[1].bounds,
            Some(Rect {
                x: 10.0,
                y: 20.0,
                width: 13.0,
                height: 13.0
            })
        );
    }
}
