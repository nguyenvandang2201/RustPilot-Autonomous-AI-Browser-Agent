//! The standard Phase 3 setup of a run, shared by the CLI and the server.

use std::sync::Arc;

use rp_browser::{SessionFeatures, VisionMode};
use rp_core::SemanticFind;
use rp_llm::{ContextPolicy, LlmProvider, ModelSettings};
use rp_memory::HintStore;

use crate::agent::AgentOptions;
use crate::context;
use crate::find::LlmFinder;

/// What can be turned off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Toggles {
    pub vision: VisionMode,
    pub set_of_mark: bool,
    pub planner: bool,
    pub llm_find: bool,
    pub page_diff: bool,
    /// Server-side clearing and compaction (Claude only).
    pub context_management: bool,
}

impl Toggles {
    /// Everything on; screenshots only for models that read images.
    #[must_use]
    pub fn standard(model_vision: bool, server_context: bool) -> Self {
        Self {
            vision: if model_vision {
                VisionMode::Auto
            } else {
                VisionMode::Never
            },
            set_of_mark: model_vision,
            planner: true,
            llm_find: true,
            page_diff: true,
            context_management: server_context,
        }
    }
}

/// The actor model at low effort: planning and picking elements are easy.
#[must_use]
pub fn helper_settings(actor: &ModelSettings) -> ModelSettings {
    ModelSettings {
        effort: actor.effort.as_ref().map(|_| "low".to_owned()),
        max_tokens: actor.max_tokens.min(4096),
        ..actor.clone()
    }
}

/// Session features and agent options for a run.
#[must_use]
pub fn standard(
    llm: &Arc<dyn LlmProvider>,
    actor: &ModelSettings,
    t: Toggles,
    memory: Option<Arc<HintStore>>,
) -> (SessionFeatures, AgentOptions) {
    let helper = helper_settings(actor);
    let finder = t
        .llm_find
        .then(|| Arc::new(LlmFinder::new(Arc::clone(llm), helper.clone())));
    let planner = t.planner.then_some(helper);
    let features = SessionFeatures {
        vision: t.vision,
        set_of_mark: t.set_of_mark && t.vision != VisionMode::Never,
        page_diff: t.page_diff,
        finder: finder.clone().map(|f| f as Arc<dyn SemanticFind>),
        ..SessionFeatures::default()
    };
    let options = AgentOptions {
        learn_hints: memory.is_some() && planner.is_some(),
        planner,
        context: if t.context_management {
            context::default_policy()
        } else {
            ContextPolicy::default()
        },
        memory,
        finder,
        ..AgentOptions::default()
    };
    (features, options)
}
