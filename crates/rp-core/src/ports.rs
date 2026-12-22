//! Ports: traits the agent depends on, implemented by `rp-policy`, the CLI and tests.

use serde::{Deserialize, Serialize};

use crate::action::BrowserAction;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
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
}

/// The context of one proposed browser action.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionContext<'a> {
    pub action: &'a BrowserAction,
    /// URL of the tab the action runs on.
    pub page_url: &'a str,
    /// The element targeted (click, form_input) or holding focus (type, key).
    pub element: Option<&'a ElementInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    RequireApproval { reason: String, risk: RiskLevel },
    Deny { reason: String },
}

/// Fast, deterministic rules. Called before every navigation and every page-changing action.
pub trait Policy: Send + Sync {
    /// Checks a URL before navigating to it, and again after the navigation settled
    /// (the final URL after redirects).
    fn check_url(&self, url: &str) -> Decision;

    /// Checks an action on the page.
    fn check_action(&self, ctx: &ActionContext<'_>) -> Decision;
}

/// A request for a human to approve one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub summary: String,
    pub reason: String,
    pub risk: RiskLevel,
    pub page_url: String,
}

/// Decides approvals. The CLI asks on the terminal; tests answer from a script.
#[async_trait::async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, request: &ApprovalRequest) -> bool;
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
