//! Policy configuration (`config/policies/*.toml`).

use std::path::Path;

use rp_core::RiskLevel;
use serde::Deserialize;

/// The built-in default profile, the same file as `config/policies/default.toml`.
pub const DEFAULT_TOML: &str = include_str!("../../../config/policies/default.toml");

#[derive(Debug, Clone, Deserialize)]
pub struct PolicyConfig {
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub budget: BudgetConfig,
    #[serde(default)]
    pub rules: Vec<RuleConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NetworkConfig {
    #[serde(default = "default_schemes")]
    pub allowed_schemes: Vec<String>,
    #[serde(default = "yes")]
    pub block_private_ranges: bool,
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub deny_domains: Vec<String>,
    #[serde(default)]
    pub allow_domains: Vec<String>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            allowed_schemes: default_schemes(),
            block_private_ranges: true,
            allow_hosts: Vec::new(),
            deny_domains: Vec::new(),
            allow_domains: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    RequireApproval,
    Deny,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RuleConfig {
    pub name: String,
    #[serde(default)]
    pub element_text_any: Vec<String>,
    #[serde(default)]
    pub input_types_any: Vec<String>,
    #[serde(default)]
    pub autocomplete_any: Vec<String>,
    pub action: RuleAction,
    pub risk: RiskLevel,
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
}

fn default_schemes() -> Vec<String> {
    vec!["http".to_owned(), "https".to_owned()]
}
fn yes() -> bool {
    true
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

impl PolicyConfig {
    /// Parses a policy from TOML text.
    pub fn from_toml(text: &str, origin: &str) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: origin.to_owned(),
            source,
        })
    }

    /// Loads a named profile or a file path.
    ///
    /// `default` is built in; `test` is the default profile plus loopback access (for the fixture
    /// server). Anything else is read as a TOML file.
    pub fn load(profile_or_path: &str) -> Result<Self, ConfigError> {
        match profile_or_path {
            "default" => Self::from_toml(DEFAULT_TOML, "default"),
            "test" => {
                let mut c = Self::from_toml(DEFAULT_TOML, "default")?;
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
        assert!(c.network.block_private_ranges);
        assert!(
            c.rules
                .iter()
                .any(|r| r.name == "payment" && r.risk == RiskLevel::High)
        );
        assert_eq!(c.budget.max_steps, 40);
        let t = PolicyConfig::load("test").unwrap();
        assert!(t.network.allow_hosts.contains(&"127.0.0.1".to_owned()));
    }

    #[test]
    fn a_missing_file_is_an_error() {
        assert!(matches!(
            PolicyConfig::load("/nonexistent/policy.toml"),
            Err(ConfigError::Read { .. })
        ));
    }
}
