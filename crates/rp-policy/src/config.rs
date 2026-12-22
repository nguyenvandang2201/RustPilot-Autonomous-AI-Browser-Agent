//! Policy configuration (`config/policies/*.toml`).
//!
//! A profile has network rules, budgets, the risk of RustPilot's built-in signals, trusted
//! domains, approval settings and a list of rules. See `config/policies/default.toml` for the
//! commented format.

use std::path::Path;

use rp_core::RiskLevel;
use serde::Deserialize;

/// The built-in profiles, the same files as `config/policies/*.toml`.
pub const DEFAULT_TOML: &str = include_str!("../../../config/policies/default.toml");
pub const STRICT_TOML: &str = include_str!("../../../config/policies/strict.toml");
pub const RESEARCH_TOML: &str = include_str!("../../../config/policies/research.toml");
pub const TRUSTED_SITE_TOML: &str = include_str!("../../../config/policies/trusted-site.toml");

/// Names accepted by [`PolicyConfig::load`] besides file paths.
pub const BUILT_IN: [&str; 5] = ["default", "strict", "research", "trusted-site", "test"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    #[serde(default)]
    pub profile: ProfileConfig,
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub budget: BudgetConfig,
    #[serde(default)]
    pub risk: RiskConfig,
    #[serde(default)]
    pub trust: TrustConfig,
    #[serde(default)]
    pub approval: ApprovalConfig,
    #[serde(default)]
    pub rules: Vec<RuleConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// What happens to a page-changing action that no rule and no signal matched.
    #[serde(default = "allow")]
    pub default_action: DefaultAction,
    /// Risk of an approval asked because of `default_action`.
    #[serde(default = "medium")]
    pub default_risk: RiskLevel,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            name: default_name(),
            description: String::new(),
            default_action: DefaultAction::Allow,
            default_risk: RiskLevel::Medium,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultAction {
    Allow,
    RequireApproval,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    #[serde(default = "default_schemes")]
    pub allowed_schemes: Vec<String>,
    #[serde(default = "yes")]
    pub block_private_ranges: bool,
    /// Hosts exempt from the private-range block (exact names or IP literals).
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub deny_domains: Vec<String>,
    /// Empty: every domain that is not denied.
    #[serde(default)]
    pub allow_domains: Vec<String>,
    /// Check every request a page makes (scripts, images, frames, redirects), not only
    /// navigations.
    #[serde(default = "yes")]
    pub check_requests: bool,
    /// Resolve host names and block those that point at a private address.
    #[serde(default = "yes")]
    pub check_dns: bool,
    /// Send all browser traffic through this proxy (`http://host:port`); empty: direct.
    #[serde(default)]
    pub proxy: String,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            allowed_schemes: default_schemes(),
            block_private_ranges: true,
            allow_hosts: Vec::new(),
            deny_domains: Vec::new(),
            allow_domains: Vec::new(),
            check_requests: true,
            check_dns: true,
            proxy: String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetConfig {
    #[serde(default = "default_steps")]
    pub max_steps: u32,
    #[serde(default = "default_secs")]
    pub max_duration_secs: u64,
    #[serde(default = "default_cost")]
    pub max_cost_usd: f64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_steps: default_steps(),
            max_duration_secs: default_secs(),
            max_cost_usd: default_cost(),
        }
    }
}

/// The risk of each built-in signal (see [`crate::risk::Signal`]). A signal at or above
/// `approval_at` needs approval; `off` turns a signal off.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskConfig {
    #[serde(default = "medium")]
    pub approval_at: RiskLevel,
    #[serde(default = "low_on")]
    pub submit: SignalRisk,
    #[serde(default = "medium_on")]
    pub submit_other_site: SignalRisk,
    #[serde(default = "high_on")]
    pub credentials: SignalRisk,
    #[serde(default = "high_on")]
    pub card: SignalRisk,
    #[serde(default = "high_on")]
    pub upload: SignalRisk,
    #[serde(default = "low_on")]
    pub download: SignalRisk,
    #[serde(default = "high_on")]
    pub program: SignalRisk,
    #[serde(default = "high_on")]
    pub personal_data_to_other_site: SignalRisk,
    #[serde(default = "high_on")]
    pub secret_to_other_site: SignalRisk,
    #[serde(default = "medium_on")]
    pub checkout_page: SignalRisk,
    #[serde(default = "high_on")]
    pub suspicious_content: SignalRisk,
    #[serde(default = "medium_on")]
    pub misleading_link: SignalRisk,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            approval_at: RiskLevel::Medium,
            submit: low_on(),
            submit_other_site: medium_on(),
            credentials: high_on(),
            card: high_on(),
            upload: high_on(),
            download: low_on(),
            program: high_on(),
            personal_data_to_other_site: high_on(),
            secret_to_other_site: high_on(),
            checkout_page: medium_on(),
            suspicious_content: high_on(),
            misleading_link: medium_on(),
        }
    }
}

/// A signal's risk, or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalRisk {
    Off,
    Low,
    Medium,
    High,
}

impl SignalRisk {
    #[must_use]
    pub fn level(self) -> Option<RiskLevel> {
        match self {
            Self::Off => None,
            Self::Low => Some(RiskLevel::Low),
            Self::Medium => Some(RiskLevel::Medium),
            Self::High => Some(RiskLevel::High),
        }
    }
}

/// Sites the user trusts: approvals up to `auto_approve_max` are granted without asking.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustConfig {
    #[serde(default)]
    pub domains: Vec<String>,
    /// `None`: nothing is approved automatically.
    #[serde(default)]
    pub auto_approve_max: Option<RiskLevel>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalConfig {
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Only `reject` exists: an unanswered approval is a refusal.
    #[serde(default)]
    pub on_timeout: OnTimeout,
}

impl Default for ApprovalConfig {
    fn default() -> Self {
        Self {
            timeout_secs: default_timeout(),
            on_timeout: OnTimeout::Reject,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnTimeout {
    #[default]
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    Deny,
    RequireApproval,
    Allow,
}

/// When a rule applies.
///
/// The scope keys (`actions_any`, `domains_any`, `domains_none`) must all hold. The match keys
/// (the others) are alternatives: one of them must hit. A rule with only scope keys applies to
/// every action in its scope.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct When {
    /// Kinds of action: `click`, `type`, `key`, `form_input`, `navigate`, `drag`, `submit`
    /// (a click or Enter that sends a form).
    #[serde(default)]
    pub actions_any: Vec<String>,
    /// Host patterns of the page (`*.example.com` includes example.com).
    #[serde(default)]
    pub domains_any: Vec<String>,
    #[serde(default)]
    pub domains_none: Vec<String>,
    /// Phrases matched against the element's accessible name, as whole words after folding
    /// case and Vietnamese diacritics.
    #[serde(default)]
    pub element_text_any: Vec<String>,
    #[serde(default)]
    pub roles_any: Vec<String>,
    #[serde(default)]
    pub input_types_any: Vec<String>,
    /// Tokens of the field's `autocomplete` attribute.
    #[serde(default)]
    pub autocomplete_any: Vec<String>,
    /// Substrings of the page URL or of the link or navigation target (path and query,
    /// folded like element text).
    #[serde(default)]
    pub url_contains_any: Vec<String>,
    /// Built-in signals (`submit`, `card`, `upload`…) raised for the action.
    #[serde(default)]
    pub signals_any: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleConfig {
    pub name: String,
    pub action: RuleAction,
    /// For `require_approval` rules.
    #[serde(default = "medium")]
    pub risk: RiskLevel,
    #[serde(default)]
    pub when: When,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read policy file {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid policy file {path}: {source}")]
    Parse {
        path: String,
        source: toml::de::Error,
    },
    #[error("invalid policy {path}: {message}")]
    Invalid { path: String, message: String },
}

fn default_name() -> String {
    "custom".to_owned()
}
fn default_schemes() -> Vec<String> {
    vec!["http".to_owned(), "https".to_owned()]
}
fn yes() -> bool {
    true
}
fn allow() -> DefaultAction {
    DefaultAction::Allow
}
fn medium() -> RiskLevel {
    RiskLevel::Medium
}
fn low_on() -> SignalRisk {
    SignalRisk::Low
}
fn medium_on() -> SignalRisk {
    SignalRisk::Medium
}
fn high_on() -> SignalRisk {
    SignalRisk::High
}
fn default_steps() -> u32 {
    40
}
fn default_secs() -> u64 {
    900
}
fn default_cost() -> f64 {
    2.0
}
fn default_timeout() -> u64 {
    300
}

const ACTION_KINDS: [&str; 8] = [
    "click",
    "type",
    "key",
    "form_input",
    "navigate",
    "drag",
    "submit",
    "any",
];

impl PolicyConfig {
    /// Parses a policy from TOML text and checks it.
    pub fn from_toml(text: &str, origin: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: origin.to_owned(),
            source,
        })?;
        config.validate(origin)?;
        Ok(config)
    }

    fn validate(&self, origin: &str) -> Result<(), ConfigError> {
        let invalid = |message: String| ConfigError::Invalid {
            path: origin.to_owned(),
            message,
        };
        for r in &self.rules {
            if let Some(k) = r
                .when
                .actions_any
                .iter()
                .find(|k| !ACTION_KINDS.contains(&k.as_str()))
            {
                return Err(invalid(format!(
                    "rule `{}`: unknown action kind `{k}` (one of {})",
                    r.name,
                    ACTION_KINDS.join(", ")
                )));
            }
            if let Some(s) = r
                .when
                .signals_any
                .iter()
                .find(|s| !crate::risk::SIGNAL_NAMES.contains(&s.as_str()))
            {
                return Err(invalid(format!(
                    "rule `{}`: unknown signal `{s}` (one of {})",
                    r.name,
                    crate::risk::SIGNAL_NAMES.join(", ")
                )));
            }
        }
        if !self.network.proxy.is_empty() {
            let ok = url::Url::parse(&self.network.proxy)
                .is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "socks5") && u.has_host());
            if !ok {
                return Err(invalid(format!(
                    "network.proxy `{}` is not a proxy URL like http://127.0.0.1:3128",
                    self.network.proxy
                )));
            }
        }
        if self.approval.timeout_secs == 0 {
            return Err(invalid("approval.timeout_secs must be at least 1".into()));
        }
        Ok(())
    }

    /// Loads a named profile or a file path.
    ///
    /// `default`, `strict`, `research` and `trusted-site` are built in; `test` is the default
    /// profile plus loopback access (for the fixture server). Anything else is read as a TOML
    /// file.
    pub fn load(profile_or_path: &str) -> Result<Self, ConfigError> {
        match profile_or_path {
            "default" => Self::from_toml(DEFAULT_TOML, "default"),
            "strict" => Self::from_toml(STRICT_TOML, "strict"),
            "research" => Self::from_toml(RESEARCH_TOML, "research"),
            "trusted-site" => Self::from_toml(TRUSTED_SITE_TOML, "trusted-site"),
            "test" => {
                let mut c = Self::from_toml(DEFAULT_TOML, "default")?;
                c.profile.name = "test".to_owned();
                c.network.allow_hosts = vec![
                    "127.0.0.1".to_owned(),
                    "localhost".to_owned(),
                    "[::1]".to_owned(),
                ];
                Ok(c)
            }
            path => {
                let text = std::fs::read_to_string(Path::new(path)).map_err(|source| {
                    ConfigError::Read {
                        path: path.to_owned(),
                        source,
                    }
                })?;
                Self::from_toml(&text, path)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_profiles_parse() {
        let c = PolicyConfig::load("default").unwrap();
        assert_eq!(c.profile.name, "default");
        assert!(c.network.block_private_ranges);
        assert!(
            c.rules
                .iter()
                .any(|r| r.name == "payment" && r.risk == RiskLevel::High)
        );
        assert_eq!(c.budget.max_steps, 40);
        assert_eq!(c.approval.timeout_secs, 300);
        let t = PolicyConfig::load("test").unwrap();
        assert!(t.network.allow_hosts.contains(&"127.0.0.1".to_owned()));
        let s = PolicyConfig::load("strict").unwrap();
        assert_eq!(s.profile.default_action, DefaultAction::RequireApproval);
        let r = PolicyConfig::load("research").unwrap();
        assert!(r.rules.iter().any(|r| r.action == RuleAction::Deny));
        let ts = PolicyConfig::load("trusted-site").unwrap();
        assert_eq!(ts.trust.auto_approve_max, Some(RiskLevel::Medium));
    }

    #[test]
    fn a_missing_file_is_an_error() {
        assert!(matches!(
            PolicyConfig::load("/nonexistent/policy.toml"),
            Err(ConfigError::Read { .. })
        ));
    }

    #[test]
    fn mistakes_in_a_policy_are_reported() {
        let bad_kind = r#"
[[rules]]
name = "x"
action = "deny"
when.actions_any = ["klick"]
"#;
        assert!(matches!(
            PolicyConfig::from_toml(bad_kind, "t"),
            Err(ConfigError::Invalid { .. })
        ));
        let typo = "[network]\nblock_privat_ranges = false\n";
        assert!(matches!(
            PolicyConfig::from_toml(typo, "t"),
            Err(ConfigError::Parse { .. })
        ));
        let proxy = "[network]\nproxy = \"not a url\"\n";
        assert!(PolicyConfig::from_toml(proxy, "t").is_err());
        let signal = r#"
[[rules]]
name = "x"
action = "deny"
when.signals_any = ["teleport"]
"#;
        assert!(PolicyConfig::from_toml(signal, "t").is_err());
    }
}
