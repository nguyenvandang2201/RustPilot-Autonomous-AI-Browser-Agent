//! Deterministic safety policy (IMPLEMENTATION_PLAN.md section 4.9).
//!
//! - [`rules`]: the rule engine. Network checks, then `deny` rules, then `require_approval`
//!   rules and built-in risk signals, then `allow` rules, then the profile's default.
//! - [`risk`]: built-in signals from the kind of action, the element's form and the data.
//! - [`egress`]: browser flags for the egress proxy.
//! - [`secrets`]: the encrypted vault behind `{{secret:name}}` placeholders.
//! - [`injection`]: heuristics for instructions hidden in page content.
//! - [`redact`]: masking of credentials in logs and traces.
//!
//! Profiles live in `config/policies/` (`default`, `strict`, `research`, `trusted-site`).

pub mod config;
pub mod egress;
pub mod injection;
pub mod net;
pub mod redact;
pub mod risk;
pub mod rules;
pub mod secrets;

pub use config::{ConfigError, PolicyConfig};
pub use redact::redact;
pub use rules::RulePolicy;
pub use secrets::{SecretInfo, Vault, VaultError};
