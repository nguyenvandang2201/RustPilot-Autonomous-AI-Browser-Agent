//! Checkpoints: what a run needs to go on in another process after the one running it stops
//! (a worker that died, a node that was drained).
//!
//! A checkpoint is saved after each model turn that asks for actions (with those actions
//! pending) and after each step. The conversation is kept verbatim: providers check that the
//! history they get back is the one they produced (ADR-003).
//!
//! Approvals are never kept. An action whose result was not saved is reported to the model as
//! interrupted ("may or may not have taken effect"), and if it proposes it again, the policy
//! asks for approval again.

use async_trait::async_trait;
use rp_core::{Plan, TaskId, TaskSpec, ToolCall};
use rp_llm::{SessionState, Usage};
use rp_memory::WorkingMemory;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::RunStats;

/// The version of the checkpoint format.
pub const CHECKPOINT_VERSION: u32 = 1;

/// The state of a run between two of its steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub version: u32,
    pub task_id: TaskId,
    pub spec: TaskSpec,
    /// Steps begun.
    pub step: u32,
    /// The sequence number of the last event emitted.
    pub seq: u64,
    pub usage: Usage,
    pub stats: RunStats,
    /// Time the run used, pauses left out.
    pub elapsed_ms: u64,
    pub plan: Plan,
    pub memory: WorkingMemory,
    /// Recent observations, for the judge.
    pub observations: Vec<String>,
    pub page_url: String,
    pub judge_retries: u32,
    pub loops: u32,
    pub answer: Option<String>,
    /// The site whose hints were shown at the start.
    pub hint_domain: Option<String>,
    /// Calls of the last model turn that had not all finished when this was saved.
    pub pending: Vec<ToolCall>,
    pub session: SessionState,
    /// [`crate::Executor::export_state`].
    pub browser: Option<Value>,
}

/// Where checkpoints go.
#[async_trait]
pub trait Checkpointer: Send + Sync {
    /// Saves the latest checkpoint of a task, replacing the one before. A failure is logged
    /// and the run goes on (it only loses the chance to resume from here).
    async fn save(&self, checkpoint: &Checkpoint) -> Result<(), String>;
}

/// The tool result of a call that was running when the worker stopped.
pub(crate) const INTERRUPTED: &str = "Interrupted: the worker running this task stopped while \
    this call was running, so it may or may not have taken effect. Check the page before doing \
    it again. An action that needs approval will be asked for again.";

/// The note after a resume.
pub(crate) fn resumed_note(tabs: Option<usize>, restore_error: Option<&str>) -> String {
    let browser = match (tabs, restore_error) {
        (_, Some(e)) => format!(
            "The browser could not be brought back to where it was ({e}): you may need to open \
             the page again."
        ),
        (Some(n), None) => format!(
            "The browser was opened again with {n} tab(s) at their last pages and the same \
             cookies."
        ),
        (None, None) => "The browser starts afresh.".to_owned(),
    };
    format!(
        "The task moved to another worker and goes on from here. {browser} Read the page before \
         acting: element references from before are gone."
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_checkpoint_survives_json() {
        let cp = Checkpoint {
            version: CHECKPOINT_VERSION,
            task_id: TaskId::new(),
            spec: TaskSpec {
                prompt: "p".into(),
                start_url: None,
                limits: rp_core::Limits::default(),
                policy_profile: "default".into(),
                model_profile: "default".into(),
            },
            step: 3,
            seq: 40,
            usage: Usage {
                input_tokens: 10,
                cost_usd: 0.5,
                ..Usage::default()
            },
            stats: RunStats::default(),
            elapsed_ms: 1_234,
            plan: Plan::default(),
            memory: WorkingMemory::new(),
            observations: vec!["a → b".into()],
            page_url: "https://shop.test/".into(),
            judge_retries: 1,
            loops: 0,
            answer: None,
            hint_domain: Some("shop.test".into()),
            pending: vec![],
            session: SessionState::default(),
            browser: Some(serde_json::json!({ "tabs": ["https://shop.test/"] })),
        };
        let back: Checkpoint = serde_json::from_str(&serde_json::to_string(&cp).unwrap()).unwrap();
        assert_eq!(back, cp);
    }

    #[test]
    fn the_resume_note_says_what_happened_to_the_browser() {
        assert!(resumed_note(Some(2), None).contains("2 tab(s)"));
        assert!(resumed_note(Some(2), Some("timeout")).contains("timeout"));
        assert!(resumed_note(None, None).contains("afresh"));
    }
}
