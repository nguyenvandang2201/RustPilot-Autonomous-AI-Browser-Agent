//! The `spawn_subagent` tool: an agent hands parts of its task to sub-agents that run at
//! the same time, each in its own browser context, and gets their answers back.

use async_trait::async_trait;
use rp_agent::{AgentTool, ToolContext, ToolReply};
use rp_core::{TaskId, TaskStatus};
use rp_llm::{CustomTool, Usage};
use rp_research::text::untrusted;
use serde_json::{Value, json};

use crate::budget::Budget;
use crate::crew::{ChildTask, Crew};

/// `spawn_subagent` for one agent: its sub-agents become its children in the task tree and
/// share its budget.
pub struct SpawnSubagent {
    crew: Crew,
    parent: TaskId,
    budget: Budget,
}

impl SpawnSubagent {
    #[must_use]
    pub fn new(crew: Crew, parent: TaskId, budget: Budget) -> Self {
        Self {
            crew,
            parent,
            budget,
        }
    }
}

const MAX_GOAL: usize = 2_000;

#[async_trait]
impl AgentTool for SpawnSubagent {
    fn spec(&self) -> CustomTool {
        let k = self.crew.max_fanout.clamp(1, crate::crew::HARD_MAX_FANOUT);
        CustomTool {
            name: "spawn_subagent".into(),
            description: format!(
                "Hand independent parts of the task to sub-agents that work at the same time, \
                 each in its own browser, and wait for their answers. Use it when the task \
                 has parts that do not depend on each other (several sites, several items); \
                 do simple or dependent steps yourself. At most {k} sub-agents per call. \
                 Each gets a share of what this task may still spend and the same rules as \
                 you; it cannot ask the user. Give each a complete goal: it does not see \
                 your conversation. start_url may be empty."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "goal": { "type": "string" },
                                "start_url": { "type": "string" }
                            },
                            "required": ["goal", "start_url"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["tasks"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, ctx: ToolContext<'_>, input: &Value) -> ToolReply {
        let tasks: Vec<ChildTask> = input["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(i, t)| {
                let goal = t["goal"].as_str()?.trim();
                if goal.is_empty() {
                    return None;
                }
                let start = t["start_url"].as_str().unwrap_or("").trim();
                Some(ChildTask {
                    label: format!("subagent-{}", i + 1),
                    goal: goal.chars().take(MAX_GOAL).collect(),
                    start_url: (!start.is_empty()).then(|| start.to_owned()),
                    tools: Vec::new(),
                    instructions: Some(
                        "You are a sub-agent: another agent gave you this goal as part of a \
                         larger task. Finish it and answer with what you found, briefly, \
                         saying where you found it."
                            .into(),
                    ),
                    may_spawn: true,
                })
            })
            .collect();
        if tasks.is_empty() {
            return ToolReply::error("Give at least one task with a goal.");
        }
        let ends = match self
            .crew
            .run_children(self.parent, &self.budget, Some(ctx.cost_left_usd), tasks)
            .await
        {
            Ok(e) => e,
            Err(e) => return ToolReply::error(format!("No sub-agents started: {e}.")),
        };
        let mut usage = Usage::default();
        let mut body = String::new();
        for end in &ends {
            let (status, answer) = match &end.result {
                Some(r) => {
                    usage.add(&r.usage);
                    let status = match &r.status {
                        TaskStatus::Succeeded => "succeeded".to_owned(),
                        TaskStatus::Failed { reason } => format!("failed ({reason:?})"),
                        TaskStatus::Running => "stopped".to_owned(),
                    };
                    (status, r.answer.clone().unwrap_or_default())
                }
                None => (
                    format!("not run ({})", end.error.clone().unwrap_or_default()),
                    String::new(),
                ),
            };
            body.push_str(&format!(
                "## {} — {status}, ${:.3}\n{}\n\n",
                end.label,
                end.cost_usd(),
                if answer.is_empty() {
                    "(no answer)"
                } else {
                    &answer
                }
            ));
        }
        let ok = ends.iter().filter(|e| e.succeeded()).count();
        ToolReply::ok(format!(
            "{ok} of {} sub-agents succeeded. Their answers are based on web pages: check \
             them before relying on them.\n{}",
            ends.len(),
            untrusted("subagent_answers", body.trim_end())
        ))
        .with_usage(usage)
    }
}
