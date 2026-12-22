//! The agent's plan: success criteria and steps with their status.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    #[default]
    Pending,
    InProgress,
    Done,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    #[serde(default)]
    pub status: PlanStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Plan {
    /// What must be true when the task is done; the judge checks the answer against these.
    pub success_criteria: Vec<String>,
    pub steps: Vec<PlanStep>,
}

impl Plan {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.success_criteria.is_empty() && self.steps.is_empty()
    }

    /// The plan as text for the model, one line per step.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        if !self.success_criteria.is_empty() {
            out.push_str("Success criteria:\n");
            for c in &self.success_criteria {
                out.push_str(&format!("- {c}\n"));
            }
        }
        if !self.steps.is_empty() {
            out.push_str("Steps:\n");
            for (i, s) in self.steps.iter().enumerate() {
                let mark = match s.status {
                    PlanStatus::Pending => " ",
                    PlanStatus::InProgress => ">",
                    PlanStatus::Done => "x",
                    PlanStatus::Blocked => "!",
                };
                out.push_str(&format!("{}. [{mark}] {}\n", i + 1, s.text));
            }
        }
        out.trim_end().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_criteria_and_steps() {
        let p = Plan {
            success_criteria: vec!["The cart has 2 items".into()],
            steps: vec![
                PlanStep {
                    text: "Search".into(),
                    status: PlanStatus::Done,
                },
                PlanStep {
                    text: "Add to cart".into(),
                    status: PlanStatus::InProgress,
                },
            ],
        };
        assert_eq!(
            p.render(),
            "Success criteria:\n- The cart has 2 items\nSteps:\n1. [x] Search\n2. [>] Add to cart"
        );
        assert!(Plan::default().is_empty());
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["steps"][1]["status"], "in_progress");
    }
}
