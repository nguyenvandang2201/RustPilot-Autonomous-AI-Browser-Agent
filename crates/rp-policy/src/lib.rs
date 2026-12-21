//! Deterministic safety policy (Phase 1 subset).
//!
//! - URL checks: only `http`/`https`, no loopback, private, link-local or other non-public
//!   addresses, domain deny/allow lists. Checked before a navigation and again on the final URL.
//! - Action rules: actions on elements whose accessible name contains a sensitive phrase
//!   (payment, deletion, sending), or that touch password and card fields, need approval.
//! - Redaction of credentials in logs and traces.
//!
//! Phase 4 extends this into the full rule engine (IMPLEMENTATION_PLAN.md section 4.9).

pub mod config;
pub mod net;
pub mod redact;
pub mod rules;

pub use config::{ConfigError, PolicyConfig};
pub use redact::redact;
pub use rules::RulePolicy;
