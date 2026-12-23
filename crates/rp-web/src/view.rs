//! Formatting and small decisions of the UI, kept free of the browser so they are tested
//! natively.

use rp_core::FailureKind;
use rp_protocol::{Highlight, TaskState, TaskSummary};
use serde_json::Value;

#[must_use]
pub fn state_label(s: TaskState) -> &'static str {
    match s {
        TaskState::Queued => "Queued",
        TaskState::Running => "Running",
        TaskState::AwaitingApproval => "Awaiting approval",
        TaskState::Paused => "Paused",
        TaskState::Succeeded => "Succeeded",
        TaskState::Failed => "Failed",
        TaskState::Cancelled => "Cancelled",
    }
}

/// Queued, running or paused: the task can still change.
#[must_use]
pub fn is_active(s: TaskState) -> bool {
    !s.is_final()
}

#[must_use]
pub fn can_pause(s: TaskState) -> bool {
    matches!(s, TaskState::Running | TaskState::AwaitingApproval)
}

#[must_use]
pub fn can_resume(s: TaskState) -> bool {
    s == TaskState::Paused
}

#[must_use]
pub fn can_cancel(s: TaskState) -> bool {
    is_active(s)
}

/// Why a task failed, in a sentence.
#[must_use]
pub fn failure_text(f: &FailureKind) -> String {
    match f {
        FailureKind::StepBudgetExceeded => "It used all its steps.".into(),
        FailureKind::TimeBudgetExceeded => "It ran out of time.".into(),
        FailureKind::CostBudgetExceeded => "It reached its cost limit.".into(),
        FailureKind::BrowserCrashed { detail } => format!("The browser failed: {detail}"),
        FailureKind::LlmError { detail } => format!("The model could not be used: {detail}"),
        FailureKind::Refused => "The model declined the task.".into(),
        FailureKind::MaxTokens => "The model's answer was cut off.".into(),
        FailureKind::JudgeRejected { feedback } => {
            format!("The answer did not pass the check: {feedback}")
        }
        FailureKind::Cancelled => "It was cancelled.".into(),
        FailureKind::Interrupted { detail } => format!("It was interrupted: {detail}"),
    }
}

#[must_use]
pub fn fmt_cost(usd: f64) -> String {
    if usd <= 0.0 {
        "$0".into()
    } else if usd < 0.01 {
        format!("${usd:.4}")
    } else {
        format!("${usd:.2}")
    }
}

#[must_use]
pub fn fmt_tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

#[must_use]
pub fn fmt_duration(ms: u64) -> String {
    let s = ms / 1000;
    match ms {
        0..1_000 => format!("{ms} ms"),
        1_000..60_000 => format!("{:.1} s", ms as f64 / 1e3),
        60_000..3_600_000 => format!("{} min {:02} s", s / 60, s % 60),
        _ => format!("{} h {:02} min", s / 3600, (s % 3600) / 60),
    }
}

/// "5 min ago" from two epoch times in milliseconds.
#[must_use]
pub fn fmt_ago(now_ms: u64, then_ms: u64) -> String {
    let s = now_ms.saturating_sub(then_ms) / 1000;
    match s {
        0..10 => "just now".into(),
        10..60 => format!("{s} s ago"),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86_400),
    }
}

/// How long a task ran (or has been running).
#[must_use]
pub fn run_time(t: &TaskSummary, now_ms: u64) -> Option<u64> {
    let start = t.started_ms?;
    Some(t.finished_ms.unwrap_or(now_ms).saturating_sub(start))
}

/// The CSS position of a mark over the live picture, in percent of the page.
#[must_use]
pub fn overlay_style(h: &Highlight) -> String {
    let pct = |v: f64, of: f64| {
        if of > 0.0 {
            (v / of * 100.0).clamp(-100.0, 200.0)
        } else {
            0.0
        }
    };
    format!(
        "left: {:.2}%; top: {:.2}%; width: {:.2}%; height: {:.2}%",
        pct(h.x, h.viewport_width),
        pct(h.y, h.viewport_height),
        pct(h.width, h.viewport_width),
        pct(h.height, h.viewport_height),
    )
}

/// `text` cut to `max` characters, with an ellipsis when cut.
#[must_use]
pub fn short(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut s: String = text.chars().take(max.saturating_sub(1)).collect();
    s.push('…');
    s
}

/// An action's input on one line.
#[must_use]
pub fn input_summary(input: &Value) -> String {
    match input {
        Value::Object(m) if m.is_empty() => String::new(),
        Value::Null => String::new(),
        other => short(&other.to_string(), 160),
    }
}

/// Puts `task` in a list ordered newest first, replacing its older copy. Sub-tasks are
/// left out: they are shown on their parent's page.
pub fn upsert(list: &mut Vec<TaskSummary>, task: TaskSummary) {
    if task.parent_id.is_some() {
        return;
    }
    if let Some(old) = list.iter_mut().find(|t| t.id == task.id) {
        *old = task;
        return;
    }
    let at = list
        .iter()
        .position(|t| t.created_ms < task.created_ms)
        .unwrap_or(list.len());
    list.insert(at, task);
}

/// Puts a sub-task of the page's task in a list ordered oldest first, replacing its older
/// copy; tasks of other parents are left out.
pub fn upsert_child(list: &mut Vec<TaskSummary>, parent: rp_core::TaskId, task: TaskSummary) {
    if task.parent_id != Some(parent) {
        return;
    }
    if let Some(old) = list.iter_mut().find(|t| t.id == task.id) {
        *old = task;
        return;
    }
    let at = list
        .iter()
        .position(|t| t.id > task.id)
        .unwrap_or(list.len());
    list.insert(at, task);
}

/// A confidence from 0 to 1 as a percentage.
#[must_use]
pub fn fmt_confidence(c: f64) -> String {
    format!("{:.0}%", (c.clamp(0.0, 1.0) * 100.0).round())
}

/// Whether a URL may be a link: only web pages (never `javascript:` and the like).
#[must_use]
pub fn is_web_url(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// A source URL as a short label: its host and the start of its path.
#[must_use]
pub fn source_label(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    short(rest.trim_end_matches('/'), 48)
}

/// The socket address for a page served from `protocol` (`http:`) and `host`.
#[must_use]
pub fn ws_url(protocol: &str, host: &str) -> String {
    let scheme = if protocol == "https:" { "wss" } else { "ws" };
    format!("{scheme}://{host}/ws")
}

/// Parses an optional number typed in a form: empty means "use the default".
pub fn parse_optional<T: std::str::FromStr>(text: &str, what: &str) -> Result<Option<T>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse()
        .map(Some)
        .map_err(|_| format!("{what}: `{text}` is not a number"))
}

/// Where a pointer is over the live picture, as fractions of its width and height.
#[must_use]
pub fn pointer_fraction(client: (f64, f64), rect: (f64, f64, f64, f64)) -> (f64, f64) {
    let (left, top, width, height) = rect;
    let f = |v: f64, start: f64, size: f64| {
        if size > 0.0 {
            ((v - start) / size).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    (f(client.0, left, width), f(client.1, top, height))
}

/// DevTools modifier bits: Alt 1, Ctrl 2, Meta 4, Shift 8.
#[must_use]
pub fn modifiers(alt: bool, ctrl: bool, meta: bool, shift: bool) -> u8 {
    u8::from(alt) | (u8::from(ctrl) << 1) | (u8::from(meta) << 2) | (u8::from(shift) << 3)
}

/// "4:05 left" until an approval is refused.
#[must_use]
pub fn time_left(expires_ms: u64, now_ms: u64) -> String {
    if expires_ms == 0 {
        return String::new();
    }
    let s = expires_ms.saturating_sub(now_ms).div_ceil(1000);
    if s == 0 {
        "refusing…".into()
    } else {
        format!("{}:{:02} left", s / 60, s % 60)
    }
}

/// The value to send with an approval: only when the user changed it.
#[must_use]
pub fn edited_value(original: Option<&str>, current: &str) -> Option<String> {
    match original {
        Some(o) if o != current => Some(current.to_owned()),
        _ => None,
    }
}

/// A note to send, or none when it is blank.
#[must_use]
pub fn note_of(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

#[cfg(test)]
mod tests {
    use rp_core::TaskId;
    use serde_json::json;

    use super::*;

    fn task(created_ms: u64) -> TaskSummary {
        TaskSummary {
            id: TaskId::new(),
            parent_id: None,
            kind: rp_protocol::TaskKind::Agent,
            prompt: "p".into(),
            state: TaskState::Queued,
            created_ms,
            started_ms: None,
            finished_ms: None,
            steps: 0,
            tokens_in: 0,
            tokens_out: 0,
            cost_usd: 0.0,
            answer: None,
            failure: None,
        }
    }

    #[test]
    fn takeover_and_approval_helpers() {
        assert_eq!(
            pointer_fraction((150.0, 60.0), (50.0, 10.0, 400.0, 200.0)),
            (0.25, 0.25)
        );
        assert_eq!(
            pointer_fraction((0.0, 999.0), (50.0, 10.0, 400.0, 200.0)),
            (0.0, 1.0)
        );
        assert_eq!(
            pointer_fraction((1.0, 1.0), (0.0, 0.0, 0.0, 0.0)),
            (0.0, 0.0)
        );
        assert_eq!(modifiers(false, true, false, true), 10);
        assert_eq!(modifiers(true, false, true, false), 5);
        assert_eq!(time_left(10_000, 5_500), "0:05 left");
        assert_eq!(time_left(400_000, 155_000), "4:05 left");
        assert_eq!(time_left(1_000, 2_000), "refusing…");
        assert_eq!(time_left(0, 2_000), "");
        assert_eq!(edited_value(Some("a"), "a"), None);
        assert_eq!(edited_value(Some("a"), "b").as_deref(), Some("b"));
        assert_eq!(edited_value(None, "b"), None);
        assert_eq!(note_of("  "), None);
        assert_eq!(note_of(" ok ").as_deref(), Some("ok"));
        assert_eq!(
            state_label(TaskState::AwaitingApproval),
            "Awaiting approval"
        );
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(fmt_cost(0.0), "$0");
        assert_eq!(fmt_cost(0.0042), "$0.0042");
        assert_eq!(fmt_cost(1.234), "$1.23");
        assert_eq!(fmt_tokens(999), "999");
        assert_eq!(fmt_tokens(12_345), "12.3k");
        assert_eq!(fmt_tokens(2_500_000), "2.5M");
        assert_eq!(fmt_duration(850), "850 ms");
        assert_eq!(fmt_duration(12_300), "12.3 s");
        assert_eq!(fmt_duration(245_000), "4 min 05 s");
        assert_eq!(fmt_duration(3_720_000), "1 h 02 min");
        assert_eq!(fmt_ago(100_000, 95_000), "just now");
        assert_eq!(fmt_ago(100_000, 70_000), "30 s ago");
        assert_eq!(fmt_ago(10_000_000, 9_700_000), "5 min ago");
        assert_eq!(fmt_ago(0, 5_000), "just now");
    }

    #[test]
    fn controls_follow_the_state() {
        assert!(can_pause(TaskState::Running) && !can_pause(TaskState::Paused));
        assert!(can_resume(TaskState::Paused) && !can_resume(TaskState::Running));
        assert!(can_cancel(TaskState::Queued) && can_cancel(TaskState::Paused));
        assert!(!can_cancel(TaskState::Succeeded) && !can_cancel(TaskState::Cancelled));
    }

    #[test]
    fn a_mark_is_placed_in_percent_of_the_page() {
        let h = Highlight {
            x: 128.0,
            y: 80.0,
            width: 640.0,
            height: 40.0,
            viewport_width: 1280.0,
            viewport_height: 800.0,
        };
        assert_eq!(
            overlay_style(&h),
            "left: 10.00%; top: 10.00%; width: 50.00%; height: 5.00%"
        );
        let zero = Highlight {
            viewport_width: 0.0,
            ..h
        };
        assert!(overlay_style(&zero).starts_with("left: 0.00%"));
    }

    #[test]
    fn text_is_cut_on_characters() {
        assert_eq!(short("  hello  ", 10), "hello");
        assert_eq!(short("Tiếng Việt có dấu", 6), "Tiếng…");
        assert_eq!(input_summary(&json!({})), "");
        assert_eq!(
            input_summary(&json!({"url": "https://a.test"})),
            r#"{"url":"https://a.test"}"#
        );
    }

    #[test]
    fn the_list_stays_newest_first() {
        let mut list = vec![task(30), task(10)];
        let mid = task(20);
        upsert(&mut list, mid.clone());
        assert_eq!(
            list.iter().map(|t| t.created_ms).collect::<Vec<_>>(),
            [30, 20, 10]
        );
        let mut changed = mid.clone();
        changed.state = TaskState::Running;
        upsert(&mut list, changed);
        assert_eq!(list.len(), 3);
        assert_eq!(list[1].state, TaskState::Running);
        upsert(&mut list, task(5));
        assert_eq!(list.last().map(|t| t.created_ms), Some(5));
    }

    #[test]
    fn small_helpers() {
        assert_eq!(ws_url("http:", "127.0.0.1:7878"), "ws://127.0.0.1:7878/ws");
        assert_eq!(ws_url("https:", "pilot.test"), "wss://pilot.test/ws");
        assert_eq!(parse_optional::<u32>(" ", "steps"), Ok(None));
        assert_eq!(parse_optional::<u32>("12", "steps"), Ok(Some(12)));
        assert!(parse_optional::<u32>("x", "steps").is_err());
        assert!(failure_text(&FailureKind::Cancelled).contains("cancelled"));
    }

    #[test]
    fn sub_tasks_stay_out_of_the_task_list_and_go_under_their_parent() {
        let parent = task(1);
        let mut list = vec![parent.clone()];
        let mut child = task(2);
        child.parent_id = Some(parent.id);
        upsert(&mut list, child.clone());
        assert_eq!(list.len(), 1);

        let mut children = Vec::new();
        let mut second = task(3);
        second.parent_id = Some(parent.id);
        upsert_child(&mut children, parent.id, second.clone());
        upsert_child(&mut children, parent.id, child.clone());
        // Oldest (smallest id) first.
        assert_eq!(
            children.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![child.id, second.id]
        );
        child.steps = 7;
        upsert_child(&mut children, parent.id, child.clone());
        assert_eq!(children[0].steps, 7);
        upsert_child(&mut children, parent.id, task(4));
        assert_eq!(children.len(), 2);
    }

    #[test]
    fn findings_are_labelled_shortly() {
        assert_eq!(fmt_confidence(0.904), "90%");
        assert_eq!(fmt_confidence(1.7), "100%");
        assert_eq!(
            source_label("https://www.stats.test/lanh/"),
            "stats.test/lanh"
        );
        assert_eq!(source_label("http://a.test"), "a.test");
        assert!(is_web_url("https://a.test/x"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("data:text/html,x"));
    }
}
