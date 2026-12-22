//! Detects an agent that is stuck: the same action on an unchanged page, or many actions that
//! change nothing.
//!
//! Each action gets a key from the page it ran on (URL and a fingerprint of the page's
//! content) and from what it did (member and target). Clicking "Next" on a list that changes
//! each time gives a new key each time, so only real repetition is caught.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};

use rp_core::ToolCall;
use serde_json::Value;

/// Steps an action stays in the window.
pub const WINDOW_STEPS: u32 = 6;
/// The same action this many times inside the window is a loop.
pub const REPEAT_THRESHOLD: usize = 3;
/// Acting steps in a row that leave the page unchanged.
pub const NO_PROGRESS_STEPS: u32 = 4;

/// Members that only look at the page.
const READS: &[&str] = &[
    "read_page",
    "find",
    "get_page_text",
    "screenshot",
    "zoom",
    "list_tabs",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopSignal {
    /// The same action on the same page state, `times` times within the window.
    Repeated { member: String, times: usize },
    /// `steps` acting steps in a row left the page as it was.
    NoProgress { steps: u32 },
}

impl LoopSignal {
    /// The note for the model.
    #[must_use]
    pub fn hint(&self) -> String {
        match self {
            Self::Repeated { member, times } => format!(
                "You have called `{member}` with the same target {times} times on a page that did not change. \
                 It is not working. Read the page again (read_page or screenshot) and try a different approach, \
                 or explain in your answer why the task cannot be done."
            ),
            Self::NoProgress { steps } => format!(
                "Your last {steps} actions did not change the page. Check whether they had any effect: \
                 the element may be the wrong one, hidden, or disabled, or the page may need something else first. \
                 Try a different approach."
            ),
        }
    }
}

/// What an action targets, coarse enough that retries of "the same" action match.
fn target_of(call: &ToolCall) -> String {
    let i = &call.input;
    // 16-pixel cells: a click a few pixels off is the same click.
    let cell = |x: f64, y: f64| format!("@{},{}", (x / 16.0).floor(), (y / 16.0).floor());
    let coord = |v: &Value| -> Option<String> {
        let a = v.as_array()?;
        Some(cell(a.first()?.as_f64()?, a.get(1)?.as_f64()?))
    };
    // A `target` (or `from`) object: `{type: ref, ref}` or `{type: coordinate, x, y}`.
    let element = |v: &Value| -> Option<String> {
        if let Some(r) = v.get("ref").and_then(Value::as_str) {
            return Some(format!("ref={r}"));
        }
        Some(cell(v.get("x")?.as_f64()?, v.get("y")?.as_f64()?))
    };
    let mut parts = Vec::new();
    for k in ["from", "target"] {
        if let Some(e) = i.get(k).and_then(element) {
            parts.push(format!("{k}:{e}"));
        }
    }
    for k in [
        "ref",
        "url",
        "text",
        "query",
        "tab_id",
        "scroll_direction",
        "value",
        "filter",
    ] {
        if let Some(v) = i.get(k).filter(|v| !v.is_null()) {
            parts.push(format!("{k}={v}"));
        }
    }
    if let Some(c) = i.get("coordinate").and_then(coord) {
        parts.push(c);
    }
    parts.join("|")
}

fn page_key(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

#[derive(Debug, Default)]
pub struct LoopDetector {
    /// (step, key, member) of recent actions.
    window: VecDeque<(u32, u64, String)>,
    unchanged: u32,
}

impl LoopDetector {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one step: the URL and fingerprint before its actions, the browser calls, and the
    /// fingerprint after them. Returns a signal at most once per loop.
    pub fn record(
        &mut self,
        step: u32,
        url: &str,
        before: Option<u64>,
        calls: &[ToolCall],
        after: Option<u64>,
    ) -> Option<LoopSignal> {
        let browser: Vec<&ToolCall> = calls
            .iter()
            .filter(|c| c.toolset.is_some() || rp_llm::tools::is_browser_member(&c.name))
            .collect();
        if browser.is_empty() {
            return None;
        }
        for c in &browser {
            let mut h = DefaultHasher::new();
            page_key(url).hash(&mut h);
            before.hash(&mut h);
            c.name.hash(&mut h);
            target_of(c).hash(&mut h);
            self.window.push_back((step, h.finish(), c.name.clone()));
        }
        while self
            .window
            .front()
            .is_some_and(|(s, _, _)| step.saturating_sub(*s) >= WINDOW_STEPS)
        {
            self.window.pop_front();
        }

        let acting = browser.iter().any(|c| !READS.contains(&c.name.as_str()));
        if acting {
            match (before, after) {
                (Some(b), Some(a)) if a == b => self.unchanged += 1,
                _ => self.unchanged = 0,
            }
        }

        if let Some((member, times)) = self.most_repeated()
            && times >= REPEAT_THRESHOLD
        {
            self.window.clear();
            self.unchanged = 0;
            return Some(LoopSignal::Repeated { member, times });
        }
        if self.unchanged >= NO_PROGRESS_STEPS {
            let steps = self.unchanged;
            self.unchanged = 0;
            self.window.clear();
            return Some(LoopSignal::NoProgress { steps });
        }
        None
    }

    fn most_repeated(&self) -> Option<(String, usize)> {
        let mut best: Option<(String, usize)> = None;
        for (_, key, member) in &self.window {
            let n = self.window.iter().filter(|(_, k, _)| k == key).count();
            if best.as_ref().is_none_or(|(_, b)| n > *b) {
                best = Some((member.clone(), n));
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(name: &str, input: Value) -> ToolCall {
        ToolCall {
            id: "t".into(),
            name: name.into(),
            input,
            toolset: Some("browser".into()),
        }
    }

    fn click(r: &str) -> ToolCall {
        call(
            "left_click",
            json!({ "target": { "type": "ref", "ref": r } }),
        )
    }

    /// One step of a trace: URL, fingerprint before, calls, fingerprint after.
    type Step = (&'static str, u64, Vec<ToolCall>, u64);

    fn run(trace: Vec<Step>) -> Vec<LoopSignal> {
        let mut d = LoopDetector::new();
        trace
            .into_iter()
            .enumerate()
            .filter_map(|(i, (url, b, calls, a))| {
                d.record(i as u32 + 1, url, Some(b), &calls, Some(a))
            })
            .collect()
    }

    /// Ordinary work that must never be flagged.
    fn legitimate() -> Vec<Vec<Step>> {
        let u = "http://shop/list";
        vec![
            // Paging through a list with the same "Next" button: the page changes each time.
            (0..10)
                .map(|i| (u, i, vec![click("ref_9")], i + 1))
                .collect(),
            // Filling a form: different fields.
            (0..6)
                .map(|i| {
                    let r = format!("ref_{i}");
                    let r: &'static str = Box::leak(r.into_boxed_str());
                    (
                        u,
                        i,
                        vec![click(r), call("type", json!({ "text": "x" }))],
                        i + 1,
                    )
                })
                .collect(),
            // Reading the same page a few times, then acting.
            vec![
                (u, 1, vec![call("read_page", json!({}))], 1),
                (u, 1, vec![call("find", json!({ "query": "giỏ hàng" }))], 1),
                (
                    u,
                    1,
                    vec![call("read_page", json!({ "filter": "interactive" }))],
                    1,
                ),
                (u, 1, vec![click("ref_3")], 2),
            ],
            // Infinite scroll: each scroll loads more.
            (0..8)
                .map(|i| {
                    (
                        u,
                        i,
                        vec![call(
                            "scroll",
                            json!({ "target": { "type": "coordinate", "x": 640, "y": 400 }, "scroll_direction": "down" }),
                        )],
                        i + 1,
                    )
                })
                .collect(),
            // Waiting for a slow page, which then changes.
            vec![
                (u, 5, vec![call("wait", json!({ "duration": 1 }))], 5),
                (u, 5, vec![call("wait", json!({ "duration": 1 }))], 6),
                (u, 6, vec![click("ref_1")], 7),
            ],
            // Retrying a click once after a failure, on a page that changed in between.
            vec![
                (u, 1, vec![click("ref_4")], 1),
                (u, 1, vec![call("read_page", json!({}))], 2),
                (u, 2, vec![click("ref_4")], 3),
            ],
            // Two tabs, switching back and forth while comparing.
            (0..6)
                .map(|i| {
                    let tab = if i % 2 == 0 { "tab-1" } else { "tab-2" };
                    (
                        u,
                        i,
                        vec![
                            call("switch_tab", json!({ "tab_id": tab })),
                            call("get_page_text", json!({})),
                        ],
                        i + 1,
                    )
                })
                .collect(),
            // Navigating between pages of a site.
            ["a", "b", "c", "a", "d", "a"]
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let url: &'static str = Box::leak(format!("http://site/{p}").into_boxed_str());
                    (
                        url,
                        i as u64,
                        vec![call("navigate", json!({ "url": url }))],
                        i as u64 + 100,
                    )
                })
                .collect(),
        ]
    }

    /// A stuck agent that must be flagged.
    fn stuck() -> Vec<Vec<Step>> {
        let u = "http://shop/cart";
        vec![
            // Clicking a disabled button again and again.
            (0..4).map(|_| (u, 7, vec![click("ref_2")], 7)).collect(),
            // Coordinate clicks a few pixels apart on a canvas that does not react.
            (0..4)
                .map(|i| {
                    (
                        u,
                        3,
                        vec![call(
                            "left_click",
                            json!({ "target": { "type": "coordinate", "x": 200 + i, "y": 300 - i } }),
                        )],
                        3,
                    )
                })
                .collect(),
            // Different actions, none of which changes anything.
            ["ref_1", "ref_2", "ref_3", "ref_4", "ref_5"]
                .iter()
                .map(|r| (u, 9, vec![click(r)], 9))
                .collect(),
            // Scrolling at the end of a page.
            (0..4)
                .map(|_| {
                    (
                        u,
                        4,
                        vec![call(
                            "scroll",
                            json!({ "target": { "type": "coordinate", "x": 640, "y": 400 }, "scroll_direction": "down" }),
                        )],
                        4,
                    )
                })
                .collect(),
            // Navigating to the same failing URL.
            (0..3)
                .map(|_| {
                    (
                        u,
                        1,
                        vec![call("navigate", json!({ "url": "http://down/" }))],
                        1,
                    )
                })
                .collect(),
        ]
    }

    #[test]
    fn ordinary_work_is_never_flagged() {
        let traces = legitimate();
        let flagged: Vec<usize> = traces
            .into_iter()
            .enumerate()
            .filter(|(_, t)| !run(t.clone()).is_empty())
            .map(|(i, _)| i)
            .collect();
        assert!(flagged.is_empty(), "false positives in traces {flagged:?}");
    }

    #[test]
    fn stuck_agents_are_flagged() {
        for (i, t) in stuck().into_iter().enumerate() {
            assert!(!run(t).is_empty(), "trace {i} was not flagged");
        }
    }

    #[test]
    fn the_signal_says_what_repeats_and_fires_once() {
        let u = "http://x/";
        let signals = run((0..5).map(|_| (u, 1, vec![click("ref_2")], 1)).collect());
        assert_eq!(
            signals[0],
            LoopSignal::Repeated {
                member: "left_click".into(),
                times: 3
            }
        );
        assert_eq!(signals.len(), 1, "the window starts over after a signal");
        assert!(signals[0].hint().contains("`left_click`"));
    }

    #[test]
    fn old_actions_leave_the_window() {
        let u = "http://x/";
        let mut d = LoopDetector::new();
        // The same click at steps 1, 7 and 13 never has three copies inside six steps.
        for step in 1..=13 {
            let (calls, before) = if step % 6 == 1 {
                (vec![click("ref_1")], 1)
            } else {
                (vec![call("read_page", json!({}))], u64::from(step) + 100)
            };
            assert_eq!(d.record(step, u, Some(before), &calls, Some(2)), None);
        }
    }

    #[test]
    fn own_tools_and_unknown_fingerprints_do_not_count() {
        let mut d = LoopDetector::new();
        let own = ToolCall {
            id: "t".into(),
            name: "save_finding".into(),
            input: json!({ "key": "a", "value": "b" }),
            toolset: None,
        };
        for step in 1..=6 {
            assert_eq!(
                d.record(
                    step,
                    "http://x/",
                    Some(1),
                    std::slice::from_ref(&own),
                    Some(1)
                ),
                None
            );
        }
        // Without fingerprints, no-progress cannot be judged.
        for step in 1..=6 {
            let c = click(&format!("ref_{step}"));
            assert_eq!(d.record(step, "http://x/", None, &[c], None), None);
        }
    }

    #[test]
    fn targets_are_read_from_the_tool_schema() {
        let key = |input: Value| target_of(&call("left_click", input));
        let r = |r: &str| json!({ "target": { "type": "ref", "ref": r } });
        let xy = |x: u32, y: u32| json!({ "target": { "type": "coordinate", "x": x, "y": y } });
        assert_ne!(key(r("ref_1")), key(r("ref_2")));
        assert_eq!(key(xy(200, 300)), key(xy(203, 298)));
        assert_ne!(key(xy(200, 300)), key(xy(260, 300)));
        let drag = |to: u32| {
            json!({
                "from": { "type": "ref", "ref": "ref_1" },
                "target": { "type": "coordinate", "x": to, "y": 10 }
            })
        };
        assert_ne!(key(drag(10)), key(drag(400)));
        // The legacy flat shape still works.
        assert_ne!(
            key(json!({ "ref": "ref_1" })),
            key(json!({ "ref": "ref_2" }))
        );
    }
}
