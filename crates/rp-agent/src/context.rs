//! Context management for long tasks.
//!
//! Every browser action adds a tool result (page text, screenshots) to the conversation, so a
//! long task grows its prompt each turn and its cost grows with the square of its length.
//! Two server-side mechanisms keep it bounded, so cost grows about linearly:
//!
//! - old tool results are cleared (`clear_tool_uses_20250919`) once the prompt passes a size,
//!   keeping the most recent ones and the uses of RustPilot's own memory tools;
//! - past a larger size, the earlier conversation is compacted into a summary.
//!
//! What the agent must not lose goes through `save_finding` (working memory) and the plan,
//! which are repeated to the model after a compaction.

use rp_core::Plan;
use rp_llm::{ClearToolUses, ContextPolicy, CustomTool};
use rp_memory::WorkingMemory;
use serde_json::json;

/// Tools whose uses are never cleared: they hold what the agent decided to keep.
pub const KEPT_TOOLS: [&str; 3] = ["save_finding", "update_plan", "ask_human"];

/// The policy for Claude sessions.
#[must_use]
pub fn default_policy() -> ContextPolicy {
    ContextPolicy {
        clear_tool_uses: Some(ClearToolUses {
            trigger_tokens: 60_000,
            keep_tool_uses: 6,
            // A clear invalidates the prompt cache after it; only clear when it is worth it.
            clear_at_least_tokens: 20_000,
            exclude_tools: KEPT_TOOLS.iter().map(|s| (*s).to_owned()).collect(),
        }),
        compact_at_tokens: Some(150_000),
    }
}

/// The `save_finding` tool.
#[must_use]
pub fn save_finding_tool() -> CustomTool {
    CustomTool {
        name: "save_finding".into(),
        description: "Save a fact you will need later in this task (a price, a name, a count, an \
                      answer to part of the task). Old page contents are removed from the conversation \
                      as the task grows, but saved findings are kept and shown to the checker of your \
                      answer. Saving the same key again replaces the value."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "key": { "type": "string", "description": "A short name, such as \"price_of_x\"." },
                "value": { "type": "string", "description": "The fact, with units and where it came from." }
            },
            "required": ["key", "value"],
            "additionalProperties": false
        }),
    }
}

/// The note sent after the conversation was compacted: the plan and the findings, which the
/// summary may have shortened.
#[must_use]
pub fn after_compaction(plan: &Plan, memory: &WorkingMemory) -> Option<String> {
    let mut parts = Vec::new();
    if !plan.is_empty() {
        parts.push(format!("Your current plan:\n{}", plan.render()));
    }
    if !memory.is_empty() {
        parts.push(format!("Findings you saved:\n{}", memory.render()));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "The earlier conversation was summarized to save space. {}",
            parts.join("\n\n")
        )
    })
}

#[cfg(test)]
mod tests {
    use rp_core::{PlanStatus, PlanStep};

    use super::*;

    #[test]
    fn the_policy_keeps_memory_tools() {
        let p = default_policy();
        let c = p.clear_tool_uses.unwrap();
        assert!(c.exclude_tools.contains(&"save_finding".to_owned()));
        assert!(c.trigger_tokens < p.compact_at_tokens.unwrap());
        assert!(c.clear_at_least_tokens < c.trigger_tokens);
    }

    #[test]
    fn the_note_after_compaction_repeats_plan_and_findings() {
        assert_eq!(
            after_compaction(&Plan::default(), &WorkingMemory::new()),
            None
        );
        let plan = Plan {
            success_criteria: vec![],
            steps: vec![PlanStep {
                text: "Compare prices".into(),
                status: PlanStatus::InProgress,
            }],
        };
        let mut m = WorkingMemory::new();
        m.save("a", "1", "", 1);
        let note = after_compaction(&plan, &m).unwrap();
        assert!(note.contains("1. [>] Compare prices"));
        assert!(note.contains("- a: 1"));
    }
}
