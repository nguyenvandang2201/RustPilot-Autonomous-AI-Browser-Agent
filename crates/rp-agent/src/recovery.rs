//! Recovery: what to do after an action or a model call fails.
//!
//! Tool errors already tell the model what went wrong. The recovery engine adds what one
//! error message cannot: a pattern over several failures (a reference that keeps going stale,
//! a page that keeps failing to load) and retries of model calls that failed for temporary
//! reasons (rate limits, overload).

use std::collections::HashMap;
use std::time::Duration;

use rp_core::ToolOutcome;

/// Kinds of failed browser actions, read from the error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureClass {
    /// A reference from an older read of the page.
    StaleRef,
    /// Hidden, zero-size or disabled element.
    NotInteractable,
    /// A page or resource did not load (`net::ERR_*`).
    NavigationError,
    /// Chrome did not answer in time.
    Timeout,
    /// Blocked by the URL or action policy.
    PolicyBlocked,
    /// The user refused an approval.
    ApprovalDenied,
    /// The call's input was wrong (unknown member, missing field, bad URL).
    InvalidInput,
    /// Skipped because an earlier call of the same turn failed.
    NotExecuted,
    Other,
}

impl FailureClass {
    /// Whether retrying in another way can work (as opposed to policy decisions).
    #[must_use]
    pub fn recoverable(self) -> bool {
        !matches!(
            self,
            Self::PolicyBlocked | Self::ApprovalDenied | Self::NotExecuted
        )
    }
}

/// Classifies the text of a failed tool result.
#[must_use]
pub fn classify(text: &str) -> FailureClass {
    let t = text.to_lowercase();
    let has = |s: &str| t.contains(s);
    if text == rp_core::outcome::HALT_TEXT {
        FailureClass::NotExecuted
    } else if has("is stale or not found") || has("re-read the page") {
        FailureClass::StaleRef
    } else if has("blocked by policy")
        || has("is blocked:")
        || (has("navigation to") && has("is blocked"))
        || has("which is blocked")
    {
        FailureClass::PolicyBlocked
    } else if has("did not approve") {
        FailureClass::ApprovalDenied
    } else if has("net::err") || has("could not load") {
        FailureClass::NavigationError
    } else if has("did not answer within") || has("timed out") || has("timeout") {
        FailureClass::Timeout
    } else if has("has no size")
        || has("hidden")
        || has("disabled")
        || has("not visible")
        || has("cannot be clicked")
    {
        FailureClass::NotInteractable
    } else if has("invalid")
        || has("needs a")
        || has("unknown member")
        || has("no tool named")
        || has("must be")
        || has("only http and https")
        || has("no open tab has the id")
    {
        FailureClass::InvalidInput
    } else {
        FailureClass::Other
    }
}

/// What the agent loop does about a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Strategy {
    /// Nothing beyond the error text itself.
    None,
    /// A note to the model.
    Hint(String),
    /// Too many failures: make a new plan (and tell the model why).
    Replan(String),
}

/// Failed turns in a row before the agent replans.
pub const REPLAN_AFTER_FAILED_TURNS: u32 = 4;

/// Tracks failures over a run.
#[derive(Debug, Default)]
pub struct Recovery {
    /// Failures per class in a row (reset when a call of the class succeeds… or any turn does).
    streak: HashMap<FailureClass, u32>,
    failed_turns: u32,
    /// Failures seen, and how many were followed by a successful turn.
    pub seen: u32,
    pub recovered: u32,
    pending: u32,
}

impl Recovery {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Looks at the results of one turn and decides what to add.
    pub fn after_turn(&mut self, outcomes: &[ToolOutcome]) -> Strategy {
        let failure = outcomes
            .iter()
            .filter(|o| o.is_error)
            .map(|o| classify(&o.joined_text()))
            .find(|c| *c != FailureClass::NotExecuted);
        let Some(class) = failure else {
            if !outcomes.is_empty() && !outcomes.iter().any(|o| o.is_error) {
                self.failed_turns = 0;
                self.streak.clear();
                self.recovered += self.pending;
                self.pending = 0;
            }
            return Strategy::None;
        };
        if class.recoverable() {
            self.seen += 1;
            self.pending += 1;
        }
        self.failed_turns += 1;
        let n = {
            let e = self.streak.entry(class).or_default();
            *e += 1;
            *e
        };
        if self.failed_turns >= REPLAN_AFTER_FAILED_TURNS {
            self.failed_turns = 0;
            self.streak.clear();
            return Strategy::Replan(format!(
                "{REPLAN_AFTER_FAILED_TURNS} turns in a row ended with a failed action. \
                 Step back: re-read the page, check the plan, and choose a different way to reach the goal."
            ));
        }
        match (class, n) {
            (FailureClass::StaleRef, 2..) => Strategy::Hint(
                "References went stale again. Call read_page or find right before you act, \
                 and act on the fresh references in the same turn, before anything reloads the page."
                    .into(),
            ),
            (FailureClass::NotInteractable, _) => Strategy::Hint(
                "That element cannot be used as it is (hidden, disabled or without size). Scroll it into view, \
                 open the menu, tab or section that contains it, fill the fields it depends on, \
                 or use find to look for a visible alternative."
                    .into(),
            ),
            (FailureClass::NavigationError, 1) => Strategy::Hint(
                "The page did not load. Try once more; if it fails again, reach the information another way \
                 (another link, a search) or report that the site is unavailable."
                    .into(),
            ),
            (FailureClass::NavigationError, 2..) => Strategy::Replan(
                "The page failed to load several times. Do not keep retrying the same address.".into(),
            ),
            (FailureClass::Timeout, _) => Strategy::Hint(
                "The browser was slow to answer. Wait a moment (wait 2) and check the page before acting again."
                    .into(),
            ),
            (FailureClass::PolicyBlocked, _) => Strategy::Hint(
                "This is blocked by RustPilot's policy. Do not try to get around it: finish with what you can \
                 and say in your answer what was blocked."
                    .into(),
            ),
            (FailureClass::InvalidInput, 2..) => Strategy::Hint(
                "Several calls had invalid input. Check the tool's parameters: references look like ref_12, \
                 a point is a target {\"type\": \"coordinate\", \"x\": …, \"y\": …} in screenshot pixels, URLs are http or https."
                    .into(),
            ),
            _ => Strategy::None,
        }
    }

    /// The share of recoverable failures that were followed by a successful turn.
    #[must_use]
    pub fn recovery_rate(&self) -> Option<f64> {
        (self.seen > 0).then(|| f64::from(self.recovered) / f64::from(self.seen))
    }
}

/// Retries of a model call that failed for a temporary reason.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryPolicy {
    pub attempts: u32,
    /// The first delay; each further retry waits twice as long.
    pub base: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 4,
            base: Duration::from_secs(2),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    /// The delay before retry number `attempt` (1-based), or `None` when out of attempts.
    #[must_use]
    pub fn delay(&self, attempt: u32) -> Option<Duration> {
        if attempt == 0 || attempt > self.attempts {
            return None;
        }
        let factor = 2u32.saturating_pow(attempt - 1);
        Some(self.base.saturating_mul(factor).min(self.max_delay))
    }
}

#[cfg(test)]
mod tests {
    use rp_core::{ToolCall, ToolOutcome};
    use serde_json::json;

    use super::*;

    fn err(text: &str) -> ToolOutcome {
        let call = ToolCall {
            id: "t".into(),
            name: "left_click".into(),
            input: json!({}),
            toolset: Some("browser".into()),
        };
        ToolOutcome::error(&call, text)
    }

    fn ok() -> ToolOutcome {
        let call = ToolCall {
            id: "t".into(),
            name: "read_page".into(),
            input: json!({}),
            toolset: Some("browser".into()),
        };
        ToolOutcome::text(&call, "page")
    }

    #[test]
    fn browser_errors_are_classified() {
        let cases = [
            (
                "Error: ref_4 is stale or not found on the current page. Re-read the page to get fresh references.",
                FailureClass::StaleRef,
            ),
            (
                "Error: ref_2 has no size on the page, so it cannot be clicked. It may be hidden.",
                FailureClass::NotInteractable,
            ),
            (
                "Error: could not load https://x.vn/: net::ERR_CONNECTION_REFUSED",
                FailureClass::NavigationError,
            ),
            (
                "Error: Chrome did not answer within 15 seconds",
                FailureClass::Timeout,
            ),
            (
                "Error: navigation to http://10.0.0.1/ is blocked: private network",
                FailureClass::PolicyBlocked,
            ),
            (
                "Error: this action is blocked by policy: payments",
                FailureClass::PolicyBlocked,
            ),
            (
                "Error: the page went to http://evil/, which is blocked: x. The tab was cleared.",
                FailureClass::PolicyBlocked,
            ),
            (
                "Error: the user did not approve this action (payment).",
                FailureClass::ApprovalDenied,
            ),
            (
                "Error: invalid URL \"::\": relative URL without a base",
                FailureClass::InvalidInput,
            ),
            (
                "Error: form_input needs a ref target.",
                FailureClass::InvalidInput,
            ),
            (
                "Error: there is no tool named `fly`.",
                FailureClass::InvalidInput,
            ),
            (rp_core::outcome::HALT_TEXT, FailureClass::NotExecuted),
            ("Error: something odd", FailureClass::Other),
        ];
        for (text, class) in cases {
            assert_eq!(classify(text), class, "{text}");
        }
    }

    #[test]
    fn a_second_stale_reference_gets_a_hint() {
        let mut r = Recovery::new();
        let stale = err("Error: ref_4 is stale or not found on the current page.");
        assert_eq!(r.after_turn(std::slice::from_ref(&stale)), Strategy::None);
        assert!(matches!(r.after_turn(&[stale]), Strategy::Hint(h) if h.contains("read_page")));
    }

    #[test]
    fn repeated_failures_lead_to_a_new_plan() {
        let mut r = Recovery::new();
        let mut last = Strategy::None;
        for i in 0..REPLAN_AFTER_FAILED_TURNS {
            last = r.after_turn(&[err(&format!("Error: something odd {i}"))]);
        }
        assert!(matches!(last, Strategy::Replan(_)));
        // Two load failures in a row: replan at once.
        let mut r = Recovery::new();
        let down = err("Error: could not load http://x/: net::ERR_NAME_NOT_RESOLVED");
        assert!(matches!(
            r.after_turn(std::slice::from_ref(&down)),
            Strategy::Hint(_)
        ));
        assert!(matches!(r.after_turn(&[down]), Strategy::Replan(_)));
    }

    #[test]
    fn recoveries_are_counted() {
        let mut r = Recovery::new();
        assert_eq!(r.recovery_rate(), None);
        r.after_turn(&[err("Error: ref_1 is stale or not found")]);
        r.after_turn(&[ok()]);
        r.after_turn(&[err("Error: the user did not approve this action (x).")]);
        r.after_turn(&[err("Error: could not load x: net::ERR_FAILED")]);
        assert_eq!(
            (r.seen, r.recovered),
            (2, 1),
            "refusals are not recoverable"
        );
        assert_eq!(r.recovery_rate(), Some(0.5));
        // A turn with only skipped calls says nothing new.
        r.after_turn(&[err(rp_core::outcome::HALT_TEXT)]);
        assert_eq!(r.seen, 2);
    }

    #[test]
    fn retries_back_off_exponentially_up_to_a_cap() {
        let p = RetryPolicy::default();
        let d: Vec<_> = (0..=5).map(|a| p.delay(a).map(|d| d.as_secs())).collect();
        assert_eq!(d, [None, Some(2), Some(4), Some(8), Some(16), None]);
        let p = RetryPolicy {
            attempts: 10,
            ..RetryPolicy::default()
        };
        assert_eq!(p.delay(9), Some(Duration::from_secs(30)));
    }
}
