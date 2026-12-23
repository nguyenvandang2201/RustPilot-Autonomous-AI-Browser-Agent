//! `config/llm.toml`: model profiles and prices.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;

use crate::claude::ClaudeProvider;
use crate::openai::OpenAiProvider;
use crate::types::{LlmError, LlmProvider, ModelSettings, Pricing};

const DEFAULT_TOML: &str = include_str!("../../../config/llm.toml");

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    pub default_profile: String,
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default)]
    pub pricing: BTreeMap<String, Pricing>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Anthropic,
    Openai,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub provider: ProviderKind,
    #[serde(default)]
    pub base_url: Option<String>,
    /// Name of the environment variable with the API key (OpenAI-compatible only).
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub vision: bool,
    pub actor: ModelSettings,
    pub judge: ModelSettings,
}

impl LlmConfig {
    /// The built-in configuration, or the file at `path`.
    pub fn load(path: Option<&Path>) -> Result<Self, LlmError> {
        let text = match path {
            Some(p) => std::fs::read_to_string(p)
                .map_err(|e| LlmError::Config(format!("{}: {e}", p.display())))?,
            None => DEFAULT_TOML.to_owned(),
        };
        let config: Self = toml::from_str(&text).map_err(|e| LlmError::Config(e.to_string()))?;
        for (name, p) in &config.profiles {
            for (role, settings) in [("actor", &p.actor), ("judge", &p.judge)] {
                settings
                    .check()
                    .map_err(|e| LlmError::Config(format!("profile `{name}`, {role}: {e}")))?;
            }
        }
        if !config.profiles.contains_key(&config.default_profile) {
            return Err(LlmError::Config(format!(
                "default_profile `{}` is not defined",
                config.default_profile
            )));
        }
        Ok(config)
    }

    /// The named profile, or the default one.
    pub fn profile(&self, name: Option<&str>) -> Result<(&str, &Profile), LlmError> {
        let name = name.unwrap_or(&self.default_profile);
        self.profiles
            .get_key_value(name)
            .map(|(k, v)| (k.as_str(), v))
            .ok_or_else(|| {
                let known: Vec<&str> = self.profiles.keys().map(String::as_str).collect();
                LlmError::Config(format!(
                    "no model profile `{name}` (known: {})",
                    known.join(", ")
                ))
            })
    }

    /// Builds the provider of a profile.
    pub fn provider(&self, profile: &Profile) -> Result<Arc<dyn LlmProvider>, LlmError> {
        Ok(match profile.provider {
            ProviderKind::Anthropic => Arc::new(ClaudeProvider::from_env(self.pricing.clone())?),
            ProviderKind::Openai => {
                let base = profile
                    .base_url
                    .clone()
                    .ok_or_else(|| LlmError::Config("an openai profile needs base_url".into()))?;
                let key = match &profile.api_key_env {
                    Some(var) => Some(std::env::var(var).map_err(|_| {
                        LlmError::Credentials(format!("the environment variable {var} is not set"))
                    })?),
                    None => None,
                };
                Arc::new(OpenAiProvider::new(base, key, profile.vision))
            }
        })
    }
}

/// The price of the longest model prefix that `model` starts with.
#[must_use]
pub fn price_for<'a>(pricing: &'a BTreeMap<String, Pricing>, model: &str) -> Option<&'a Pricing> {
    pricing
        .iter()
        .filter(|(k, _)| model.starts_with(k.as_str()))
        .max_by_key(|(k, _)| k.len())
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_config_loads() {
        let c = LlmConfig::load(None).unwrap();
        let (name, p) = c.profile(None).unwrap();
        assert_eq!(name, "claude");
        assert_eq!(p.provider, ProviderKind::Anthropic);
        assert_eq!(p.actor.model, "claude-opus-5-5");
        assert!(c.profile(Some("local")).is_ok());
        assert!(c.profile(Some("nope")).is_err());
        let price = price_for(&c.pricing, "claude-opus-5-5").unwrap();
        assert!((price.cost(1_000_000, 0, 0, 0) - 4.0).abs() < 1e-9);
    }
}
