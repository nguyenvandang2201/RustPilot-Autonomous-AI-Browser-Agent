//! What a run needs that the server and the workers share: the model of a task by profile,
//! and browser sessions.

use std::sync::Arc;

use async_trait::async_trait;
use rp_agent::AgentOptions;
use rp_agent::Executor;
use rp_agent::setup::Toggles;
use rp_browser::{
    Browser, ChromeConfig, LiveView, Session, SessionFeatures, SessionOptions, TakeoverHandle,
};
use rp_llm::{LlmConfig, LlmProvider, ModelSettings, ProviderKind};
use rp_memory::HintStore;

/// The model of a run.
pub struct LlmChoice {
    pub provider: Arc<dyn LlmProvider>,
    pub actor: ModelSettings,
    /// `None`: the final answer is accepted without a judge.
    pub judge: Option<ModelSettings>,
    /// Browser features for the task's session (vision, Set-of-Mark, semantic `find`).
    pub features: SessionFeatures,
    /// Planner, memory and context management for the agent.
    pub options: AgentOptions,
}

/// Picks the model for a task by profile name.
pub trait LlmSource: Send + Sync {
    /// `profile` is `default` or a profile of the LLM configuration.
    fn choose(&self, profile: &str) -> Result<LlmChoice, String>;
}

/// Models from `config/llm.toml`.
pub struct ConfigLlm {
    pub config: LlmConfig,
    pub use_judge: bool,
    /// Site hints shared by every task.
    pub memory: Option<Arc<HintStore>>,
}

impl LlmSource for ConfigLlm {
    fn choose(&self, profile: &str) -> Result<LlmChoice, String> {
        let name = (profile != "default").then_some(profile);
        let (_, p) = self.config.profile(name).map_err(|e| e.to_string())?;
        let provider = self.config.provider(p).map_err(|e| e.to_string())?;
        let toggles = Toggles::standard(p.vision, p.provider == ProviderKind::Anthropic);
        let (features, options) =
            rp_agent::setup::standard(&provider, &p.actor, toggles, self.memory.clone());
        Ok(LlmChoice {
            provider,
            actor: p.actor.clone(),
            judge: self.use_judge.then(|| p.judge.clone()),
            features,
            options,
        })
    }
}

/// A browser session as the server uses it.
#[async_trait]
pub trait TaskBrowser: Executor {
    /// A viewer of the live view, if the browser has one.
    async fn live_view(&mut self) -> Option<LiveView>;
    /// Lets a user drive the browser, if it can be driven.
    fn takeover(&self) -> Option<TakeoverHandle> {
        None
    }
    async fn close(self: Box<Self>);
}

#[async_trait]
impl TaskBrowser for Session {
    async fn live_view(&mut self) -> Option<LiveView> {
        Some(Session::live_view(self).await)
    }

    fn takeover(&self) -> Option<TakeoverHandle> {
        Some(Session::takeover(self))
    }

    async fn close(self: Box<Self>) {
        Session::close(*self).await;
    }
}

/// Where task sessions come from.
#[async_trait]
pub trait BrowserSource: Send + Sync {
    async fn open(&self, opts: SessionOptions) -> Result<Box<dyn TaskBrowser>, String>;
    /// Stops what it started (the server is stopping).
    async fn shutdown(&self) {}
}

/// One Chrome shared by every task, each in its own browser context. Chrome is started on
/// first use and again if it died.
pub struct ChromeSource {
    config: ChromeConfig,
    browser: tokio::sync::Mutex<Option<Browser>>,
}

impl ChromeSource {
    #[must_use]
    pub fn new(config: ChromeConfig) -> Self {
        Self {
            config,
            browser: tokio::sync::Mutex::new(None),
        }
    }
}

#[async_trait]
impl BrowserSource for ChromeSource {
    async fn open(&self, opts: SessionOptions) -> Result<Box<dyn TaskBrowser>, String> {
        let mut slot = self.browser.lock().await;
        let alive = match slot.as_ref() {
            Some(b) => b.is_alive().await,
            None => false,
        };
        if !alive {
            if let Some(dead) = slot.take() {
                dead.shutdown().await;
            }
            *slot = Some(
                Browser::launch(&self.config)
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        let browser = slot.as_ref().ok_or("Chrome is not running")?;
        let session = browser.new_session(opts).await.map_err(|e| e.to_string())?;
        Ok(Box::new(session))
    }

    async fn shutdown(&self) {
        if let Some(b) = self.browser.lock().await.take() {
            b.shutdown().await;
        }
    }
}
