//! CDP snapshots → [`RawSnapshot`].
//!
//! CDP responses are read through their JSON form, which follows the protocol documentation,
//! so this file does not depend on how the generated Rust types wrap indices and strings.

use std::collections::BTreeMap;
use std::time::Instant;

use chromey::cdp::browser_protocol::accessibility::GetFullAxTreeParams;
use chromey::cdp::browser_protocol::dom_snapshot::CaptureSnapshotParams;
use chromey::cdp::browser_protocol::page::{GetFrameTreeParams, GetLayoutMetricsParams};
use chromey::types::MethodId;
use chromey::{Command, Method, Page};
use rp_perception::{FrameBox, RawAxNode, RawDomNode, RawSnapshot, Rect, Viewport};
use serde::Serialize;
use serde_json::Value;

use crate::error::BrowserError;

/// Computed styles in the DOM snapshot; the order matters (see [`dom_nodes`]).
const STYLES: [&str; 8] = [
    "display",
    "visibility",
    "opacity",
    "cursor",
    "border-left-width",
    "border-top-width",
    "padding-left",
    "padding-top",
];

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

/// The frames below the top one, parents first.
fn child_frames(tree: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut queue: std::collections::VecDeque<&Value> = tree["childFrames"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    while let Some(f) = queue.pop_front() {
        if let Some(id) = f["frame"]["id"].as_str() {
            out.push(id.to_owned());
        }
        queue.extend(f["childFrames"].as_array().into_iter().flatten());
    }
    out
}

/// Captures the AX tree, the DOM snapshot and the layout metrics of a tab, concurrently.
///
/// Frames from the same site are part of the snapshot: their AX trees hang below their
/// `<iframe>` elements and their boxes are moved into the top page's coordinates. Frames
/// from other sites run in another process; they are listed in `frames` as unreadable and
/// get a note in the tree.
pub(crate) async fn snapshot(page: &Page) -> Result<RawSnapshot, BrowserError> {
    let start = Instant::now();
    let (ax, dom, metrics, tree, url, title) = tokio::join!(
        page.execute(Json(GetFullAxTreeParams::default())),
        page.execute(Json(snapshot_params())),
        page.execute(Json(GetLayoutMetricsParams::default())),
        page.execute(Json(GetFrameTreeParams::default())),
        page.url(),
        page.get_title(),
    );
    let (ax, dom, metrics) = (ax?.result, dom?.result, metrics?.result);
    // Without a frame tree the snapshot is still useful: it just has no frames.
    let frame_ids = tree
        .map(|t| child_frames(&t.result["frameTree"]))
        .unwrap_or_default();
    let frame_axes = futures::future::join_all(frame_ids.iter().map(|id| {
        page.execute(Json(GetFullAxTreeParams {
            frame_id: Some(id.clone().into()),
            ..GetFullAxTreeParams::default()
        }))
    }))
    .await;
    let cdp = start.elapsed();

    let DomCapture {
        dom,
        frames,
        owners,
    } = dom_nodes(&dom);
    let mut nodes = ax_nodes(&ax["nodes"], "");
    for (k, (id, answer)) in frame_ids.iter().zip(frame_axes).enumerate() {
        let Ok(answer) = answer else {
            tracing::debug!("no AX tree for frame {id}");
            continue;
        };
        let frame_nodes = ax_nodes(&answer.result["nodes"], &format!("f{k}:"));
        attach(&mut nodes, frame_nodes, owners.get(id).copied());
    }
    note_unreadable_frames(&mut nodes, &frames, &owners);

    let snapshot = RawSnapshot {
        url: url.ok().flatten().unwrap_or_default(),
        title: title.ok().flatten().unwrap_or_default(),
        viewport: viewport(&metrics),
        ax: nodes,
        dom,
        frames,
    };
    tracing::debug!(
        ax_nodes = snapshot.ax.len(),
        dom_nodes = snapshot.dom.len(),
        frames = snapshot.frames.len(),
        cdp_ms = cdp.as_millis(),
        total_ms = start.elapsed().as_millis(),
        "captured the page"
    );
    Ok(snapshot)
}

/// Hangs a frame's AX tree below the AX node of its `<iframe>` element.
fn attach(nodes: &mut Vec<RawAxNode>, mut frame: Vec<RawAxNode>, owner: Option<i64>) {
    let owner_index = owner.and_then(|b| nodes.iter().position(|n| n.backend_node_id == Some(b)));
    if let Some(oi) = owner_index {
        let owner_id = nodes[oi].id.clone();
        for root in frame.iter_mut().filter(|n| n.parent_id.is_none()) {
            root.parent_id = Some(owner_id.clone());
            nodes[oi].child_ids.push(root.id.clone());
        }
    }
    // Without an owner (an ignored iframe element) the frame's root stays a root of its own.
    nodes.append(&mut frame);
}

/// Adds a note below each `<iframe>` whose content is not in the snapshot.
fn note_unreadable_frames(
    nodes: &mut Vec<RawAxNode>,
    frames: &[FrameBox],
    owners: &BTreeMap<String, i64>,
) {
    for (k, f) in frames.iter().enumerate().filter(|(_, f)| !f.readable) {
        let Some(owner) = owners.get(&f.frame_id).copied() else {
            continue;
        };
        let Some(oi) = nodes.iter().position(|n| n.backend_node_id == Some(owner)) else {
            continue;
        };
        let id = format!("x{k}:note");
        let site = url::Url::parse(&f.url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| f.url.clone());
        nodes[oi].child_ids.push(id.clone());
        let parent_id = nodes[oi].id.clone();
        nodes.push(RawAxNode {
            id,
            parent_id: Some(parent_id),
            role: "StaticText".to_owned(),
            name: format!(
                "(Frame from another site, {site}: its content cannot be read here. \
                 Take a screenshot to see it and use coordinates to act in it.)"
            ),
            backend_node_id: Some(owner),
            ..RawAxNode::default()
        });
    }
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

/// The nodes of an AX tree; `prefix` keeps the ids of different frames apart.
fn ax_nodes(nodes: &Value, prefix: &str) -> Vec<RawAxNode> {
    let Some(list) = nodes.as_array() else {
        return Vec::new();
    };
    let id = |v: &Value| -> Option<String> { v.as_str().map(|s| format!("{prefix}{s}")) };
    list.iter()
        .map(|n| {
            let mut properties = BTreeMap::new();
            for p in n["properties"].as_array().into_iter().flatten() {
                if let Some(name) = p["name"].as_str() {
                    properties.insert(name.to_owned(), ax_text(&p["value"]));
                }
            }
            RawAxNode {
                id: id(&n["nodeId"]).unwrap_or_else(|| format!("{prefix}{}", n["nodeId"])),
                parent_id: id(&n["parentId"]),
                child_ids: n["childIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(id)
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

/// The DOM part of a snapshot.
struct DomCapture {
    dom: Vec<RawDomNode>,
    frames: Vec<FrameBox>,
    /// Frame id → backend node id of its `<iframe>` element.
    owners: BTreeMap<String, i64>,
}

/// One document of the DOM snapshot, as far as frames are concerned.
#[derive(Clone, Copy, Default)]
struct Placement {
    /// Where the document's viewport starts, in top-page document coordinates.
    origin: (f64, f64),
    /// The document's own scroll position (the top page's is left to the viewport).
    scroll: (f64, f64),
}

fn px(v: &str) -> f64 {
    v.trim_end_matches("px").parse().unwrap_or(0.0)
}

fn dom_nodes(snap: &Value) -> DomCapture {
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
    let docs: Vec<&Value> = snap["documents"].as_array().into_iter().flatten().collect();
    let mut placements = vec![Placement::default(); docs.len()];
    let mut placed = vec![false; docs.len()];
    if !docs.is_empty() {
        placed[0] = true;
    }
    let mut out = DomCapture {
        dom: Vec::new(),
        frames: Vec::new(),
        owners: BTreeMap::new(),
    };
    let frame_of_doc: Vec<String> = docs.iter().map(|d| s(&d["frameId"]).to_owned()).collect();
    let top_origin = docs
        .first()
        .and_then(|d| url::Url::parse(s(&d["documentURL"])).ok())
        .map(|u| u.origin());

    // Parents come before their frames in the snapshot; documents that cannot be placed
    // (an unknown parent) are skipped.
    for di in 0..docs.len() {
        if !placed[di] {
            continue;
        }
        let doc = docs[di];
        let place = placements[di];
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
        // Node index → document index of the frame it holds.
        let content_docs: BTreeMap<i64, usize> = nodes["contentDocumentIndex"]["index"]
            .as_array()
            .into_iter()
            .flatten()
            .zip(
                nodes["contentDocumentIndex"]["value"]
                    .as_array()
                    .into_iter()
                    .flatten(),
            )
            .filter_map(|(i, v)| Some((i.as_i64()?, usize::try_from(v.as_u64()?).ok()?)))
            .collect();

        let mut doc_nodes: Vec<RawDomNode> = Vec::with_capacity(names.len());
        let mut srcs: Vec<Option<String>> = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let mut node = RawDomNode {
                backend_node_id: backend.get(i).and_then(Value::as_i64).unwrap_or(-1),
                tag: s(name).to_ascii_lowercase(),
                opacity: 1.0,
                clickable: clickable.contains(&(i as i64)),
                ..RawDomNode::default()
            };
            let mut src = None;
            if let Some(a) = attrs.get(i).and_then(Value::as_array) {
                for pair in a.chunks(2) {
                    if let [k, v] = pair {
                        match s(k) {
                            "type" => node.input_type = Some(s(v).to_ascii_lowercase()),
                            "autocomplete" => node.autocomplete = Some(s(v).to_ascii_lowercase()),
                            "src" => src = Some(s(v).to_owned()),
                            _ => {}
                        }
                    }
                }
            }
            doc_nodes.push(node);
            srcs.push(src);
        }

        let layout = &doc["layout"];
        let idx = layout["nodeIndex"].as_array().cloned().unwrap_or_default();
        let bounds = layout["bounds"].as_array().cloned().unwrap_or_default();
        let styles = layout["styles"].as_array().cloned().unwrap_or_default();
        // Node index → (border box in this document, border + padding at the top left).
        let mut boxes: BTreeMap<usize, (Rect, (f64, f64))> = BTreeMap::new();
        for (k, node_index) in idx.iter().enumerate() {
            let Some(ni) = node_index.as_u64().and_then(|n| usize::try_from(n).ok()) else {
                continue;
            };
            let Some(node) = doc_nodes.get_mut(ni) else {
                continue;
            };
            let st = styles.get(k).and_then(Value::as_array);
            let style = |i: usize| st.and_then(|st| st.get(i)).map(s).unwrap_or("");
            if let Some([x, y, w, h]) = bounds
                .get(k)
                .and_then(Value::as_array)
                .and_then(|b| <&[Value; 4]>::try_from(b.as_slice()).ok())
            {
                let local = Rect {
                    x: f(x),
                    y: f(y),
                    width: f(w),
                    height: f(h),
                };
                let inset = (px(style(4)) + px(style(6)), px(style(5)) + px(style(7)));
                boxes.insert(ni, (local, inset));
                node.bounds = Some(Rect {
                    x: place.origin.0 + local.x - place.scroll.0,
                    y: place.origin.1 + local.y - place.scroll.1,
                    ..local
                });
            }
            if st.is_some() {
                node.display = style(0).to_owned();
                node.visibility = style(1).to_owned();
                node.opacity = style(2).parse().unwrap_or(1.0);
                node.cursor_pointer = style(3) == "pointer";
            }
        }

        // Frames held by this document's <iframe> elements.
        for (ni, node) in doc_nodes.iter().enumerate() {
            if node.tag != "iframe" && node.tag != "frame" {
                continue;
            }
            let Some(&(local, inset)) = boxes.get(&ni) else {
                continue;
            };
            let origin = (
                place.origin.0 + local.x - place.scroll.0 + inset.0,
                place.origin.1 + local.y - place.scroll.1 + inset.1,
            );
            let rect = Rect {
                x: origin.0,
                y: origin.1,
                width: (local.width - 2.0 * inset.0).max(0.0),
                height: (local.height - 2.0 * inset.1).max(0.0),
            };
            let parent_id = (di > 0).then(|| frame_of_doc[di].clone());
            match content_docs.get(&(ni as i64)).copied() {
                Some(ci) if ci < docs.len() && !placed[ci] => {
                    let child = docs[ci];
                    placements[ci] = Placement {
                        origin,
                        scroll: (f(&child["scrollOffsetX"]), f(&child["scrollOffsetY"])),
                    };
                    placed[ci] = true;
                    out.owners
                        .insert(frame_of_doc[ci].clone(), node.backend_node_id);
                    out.frames.push(FrameBox {
                        frame_id: frame_of_doc[ci].clone(),
                        parent_id,
                        rect,
                        url: s(&child["documentURL"]).to_owned(),
                        readable: true,
                    });
                }
                Some(_) => {}
                None => {
                    // A frame from another site runs in its own process and has no document
                    // here. A same-site frame without one has not loaded yet.
                    let Some(src) = srcs[ni].as_deref().filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let Some(abs) = url::Url::parse(s(&doc["documentURL"]))
                        .and_then(|base| base.join(src))
                        .ok()
                        .filter(|u| matches!(u.scheme(), "http" | "https"))
                    else {
                        continue;
                    };
                    if Some(abs.origin()) == top_origin {
                        continue;
                    }
                    let id = format!("oopif-{}", node.backend_node_id);
                    out.owners.insert(id.clone(), node.backend_node_id);
                    out.frames.push(FrameBox {
                        frame_id: id,
                        parent_id,
                        rect,
                        url: abs.to_string(),
                        readable: false,
                    });
                }
            }
        }
        out.dom.extend(doc_nodes);
    }
    out.dom.retain(|n| n.backend_node_id >= 0);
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
        let nodes = ax_nodes(&ax, "");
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
        let d = dom_nodes(&dom).dom;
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

    #[test]
    fn frames_are_placed_in_top_page_coordinates() {
        // Top page with a same-site iframe at (24, 200), border 1px, padding 0, holding a
        // document scrolled by 10px that has a button at (12, 95); and an iframe from
        // another site.
        let strings = json!([
            "http://127.0.0.1:1/top.html",
            "F0",
            "HTML",
            "IFRAME",
            "src",
            "calc.html",
            "block",
            "visible",
            "1",
            "auto",
            "1px",
            "0px",
            "http://127.0.0.1:1/calc.html",
            "F1",
            "BUTTON",
            "http://localhost:1/w.html"
        ]);
        let style = json!([6, 7, 8, 9, 10, 10, 11, 11]);
        let dom = json!({
            "strings": strings,
            "documents": [
                {
                    "documentURL": 0, "frameId": 1,
                    "nodes": {
                        "nodeName": [2, 3, 3],
                        "backendNodeId": [1, 2, 3],
                        "attributes": [[], [4, 5], [4, 15]],
                        "contentDocumentIndex": { "index": [1], "value": [1] }
                    },
                    "layout": {
                        "nodeIndex": [0, 1, 2],
                        "bounds": [[0, 0, 1280, 800], [24, 200, 462, 422], [600, 200, 362, 262]],
                        "styles": [style, style, style]
                    }
                },
                {
                    "documentURL": 12, "frameId": 13, "scrollOffsetX": 0, "scrollOffsetY": 10,
                    "nodes": { "nodeName": [2, 14], "backendNodeId": [10, 11], "attributes": [[], []] },
                    "layout": {
                        "nodeIndex": [0, 1],
                        "bounds": [[0, 0, 460, 600], [12, 95, 65, 21]],
                        "styles": [style, style]
                    }
                }
            ]
        });
        let c = dom_nodes(&dom);
        let button = c.dom.iter().find(|n| n.backend_node_id == 11).unwrap();
        assert_eq!(
            button.bounds,
            Some(Rect {
                x: 37.0,
                y: 286.0,
                width: 65.0,
                height: 21.0
            })
        );
        assert_eq!(c.frames.len(), 2);
        let calc = &c.frames[0];
        assert_eq!(calc.frame_id, "F1");
        assert!(calc.readable);
        assert_eq!(
            calc.rect,
            Rect {
                x: 25.0,
                y: 201.0,
                width: 460.0,
                height: 420.0
            }
        );
        assert_eq!(c.owners["F1"], 2);
        let other = &c.frames[1];
        assert!(!other.readable);
        assert_eq!(other.url, "http://localhost:1/w.html");

        // The other site's frame gets a note in the AX tree.
        let mut ax = vec![RawAxNode {
            id: "5".into(),
            role: "Iframe".into(),
            backend_node_id: Some(3),
            ..RawAxNode::default()
        }];
        note_unreadable_frames(&mut ax, &c.frames, &c.owners);
        assert_eq!(ax.len(), 2);
        assert!(ax[1].name.contains("http://localhost:1"), "{}", ax[1].name);
        assert_eq!(ax[0].child_ids, vec![ax[1].id.clone()]);
    }

    #[test]
    fn frame_trees_hang_below_their_iframes() {
        let mut nodes = ax_nodes(
            &json!([
                {"nodeId": "1", "role": {"value": "RootWebArea"}, "childIds": ["2"], "backendDOMNodeId": 1},
                {"nodeId": "2", "parentId": "1", "role": {"value": "Iframe"}, "backendDOMNodeId": 2}
            ]),
            "",
        );
        let frame = ax_nodes(
            &json!([
                {"nodeId": "1", "role": {"value": "RootWebArea"}, "childIds": ["2"], "backendDOMNodeId": 10},
                {"nodeId": "2", "parentId": "1", "role": {"value": "button"}, "name": {"value": "Tính phí"}, "backendDOMNodeId": 11}
            ]),
            "f0:",
        );
        attach(&mut nodes, frame, Some(2));
        assert_eq!(nodes[1].child_ids, vec!["f0:1".to_owned()]);
        assert_eq!(nodes[2].parent_id.as_deref(), Some("2"));
        assert_eq!(nodes[3].id, "f0:2");
        assert_eq!(nodes[3].parent_id.as_deref(), Some("f0:1"));
    }
}
