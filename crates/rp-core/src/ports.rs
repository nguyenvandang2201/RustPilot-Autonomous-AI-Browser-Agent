//! Ports: traits the agent depends on, implemented by `rp-policy`, the CLI and tests.

use serde::{Deserialize, Serialize};

use crate::action::BrowserAction;

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    #[default]
    Low,
    Medium,
    High,
}

/// The form an element belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormInfo {
    /// Where the form is sent (absolute URL), if it says.
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    /// The form has a password field.
    #[serde(default)]
    pub has_password: bool,
    /// The form has a payment card field (`autocomplete="cc-*"` or a card-like name).
    #[serde(default)]
    pub has_card: bool,
    /// The form has a file field.
    #[serde(default)]
    pub has_file: bool,
}

/// What the policy knows about the element an action targets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementInfo {
    pub role: String,
    /// Accessible name (visible text, label, `aria-label`, value of a submit button…).
    pub name: String,
    pub tag: String,
    /// `type` attribute of an `<input>`.
    pub input_type: Option<String>,
    pub autocomplete: Option<String>,
    /// Activating the element sends its form (a submit button, or Enter in a field).
    #[serde(default)]
    pub submits: bool,
    /// Where a link goes (absolute URL).
    #[serde(default)]
    pub href: Option<String>,
    /// A link with the `download` attribute.
    #[serde(default)]
    pub download: bool,
    #[serde(default)]
    pub form: Option<FormInfo>,
}

/// The context of one proposed browser action.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionContext<'a> {
    pub action: &'a BrowserAction,
    /// URL of the tab the action runs on.
    pub page_url: &'a str,
    /// The element targeted (click, form_input) or holding focus (type, key).
    pub element: Option<&'a ElementInfo>,
    /// Set when content the agent read since the last approval looked like instructions
    /// aimed at it (prompt injection): the reason, shown to the user.
    pub suspicion: Option<&'a str>,
}

impl<'a> ActionContext<'a> {
    #[must_use]
    pub fn new(action: &'a BrowserAction, page_url: &'a str) -> Self {
        Self {
            action,
            page_url,
            element: None,
            suspicion: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    RequireApproval { reason: String, risk: RiskLevel },
    Deny { reason: String },
}

/// Which network checks the executor runs besides the navigation check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Guards {
    /// Check every request a page makes ([`Policy::check_request`]).
    pub requests: bool,
    /// Resolve host names and check the addresses ([`Policy::check_resolved`]).
    pub dns: bool,
}

/// Fast, deterministic rules. Called before every navigation and every page-changing action.
pub trait Policy: Send + Sync {
    /// Checks a URL before navigating to it, and again after the navigation settled
    /// (the final URL after redirects).
    fn check_url(&self, url: &str) -> Decision;

    /// Checks an action on the page (navigations included).
    fn check_action(&self, ctx: &ActionContext<'_>) -> Decision;

    /// Checks a request a page makes (documents, scripts, images, redirects). Pages may
    /// also load `data:` and `blob:` URLs, which never reach the network.
    fn check_request(&self, url: &str) -> Decision {
        self.check_url(url)
    }

    /// Checks the addresses a host name resolved to (no private addresses behind public
    /// names).
    fn check_resolved(&self, _host: &str, _addresses: &[std::net::IpAddr]) -> Decision {
        Decision::Allow
    }

    fn guards(&self) -> Guards {
        Guards::default()
    }

    /// Checks content the agent is about to read (page text, element names, tab titles) for
    /// instructions aimed at it. Returns a short reason when it looks like prompt injection.
    fn inspect(&self, _text: &str) -> Option<String> {
        None
    }
}

/// A request for a human to approve one action.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub call_id: String,
    /// The toolset member, e.g. `left_click`.
    pub action: String,
    /// The action in words, e.g. `left_click on "Đặt hàng"`.
    pub summary: String,
    pub reason: String,
    pub risk: RiskLevel,
    pub page_url: String,
    /// The text the action enters (`type`, `form_input`), which the user may change.
    /// Secrets appear as their `{{secret:name}}` placeholder.
    pub value: Option<String>,
    /// A JPEG of the page with the element outlined. Not serialized: whoever sends a request
    /// elsewhere sends the picture its own way.
    #[serde(skip)]
    pub screenshot: Option<Vec<u8>>,
}

impl std::fmt::Debug for ApprovalRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalRequest")
            .field("call_id", &self.call_id)
            .field("summary", &self.summary)
            .field("reason", &self.reason)
            .field("risk", &self.risk)
            .field("page_url", &self.page_url)
            .field("value", &self.value)
            .field("screenshot", &self.screenshot.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}

/// The user's decision on an [`ApprovalRequest`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAnswer {
    pub approved: bool,
    /// A changed value to enter instead of the proposed one (approved actions only).
    pub value: Option<String>,
    /// A note for the agent (and the audit log).
    pub note: Option<String>,
}

impl ApprovalAnswer {
    #[must_use]
    pub fn yes() -> Self {
        Self {
            approved: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn no() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn of(approved: bool) -> Self {
        Self {
            approved,
            ..Self::default()
        }
    }
}

/// Decides approvals. The CLI asks on the terminal, the server asks the web UI, tests answer
/// from a script. Whatever cannot get an answer refuses.
#[async_trait::async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalAnswer;
}

/// Text with its `{{secret:name}}` placeholders replaced.
pub struct Revealed {
    pub text: String,
    /// The secret values used, so every output can mask them.
    pub values: Vec<String>,
}

impl std::fmt::Debug for Revealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Revealed([REDACTED])")
    }
}

/// Where secret values come from (the encrypted vault). The model only ever sees the
/// placeholders; the executor reveals them while typing.
pub trait Secrets: Send + Sync {
    /// Replaces the placeholders in `text` with their values. Fails when a secret is unknown
    /// or not bound to `host` (the host of the page that receives it). Text without
    /// placeholders comes back as it is.
    fn reveal(&self, text: &str, host: &str) -> Result<Revealed, String>;
}

/// Answers the agent's `ask_human` questions.
#[async_trait::async_trait]
pub trait Human: Send + Sync {
    /// Returns the answer, or `None` when nobody can answer (non-interactive run).
    async fn ask(&self, question: &str) -> Option<String>;
}

/// Semantic `find`: picks the page elements that match a description.
///
/// `candidates` has one element per line, each with its reference (`ref_12`); the answer is
/// the references that match, best first. The browser falls back to word matching on error.
#[async_trait::async_trait]
pub trait SemanticFind: Send + Sync {
    async fn pick(&self, query: &str, candidates: &str) -> Result<Vec<String>, String>;
}
