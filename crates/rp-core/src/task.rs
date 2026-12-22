//! Tasks, limits and final status.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Budget for one task. A task stops as soon as one limit is reached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub max_steps: u32,
    #[serde(with = "secs")]
    pub max_duration: Duration,
    pub max_cost_usd: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps: 40,
            max_duration: Duration::from_secs(900),
            max_cost_usd: 2.0,
        }
    }
}

mod secs {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_secs())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        u64::deserialize(d).map(Duration::from_secs)
    }
}

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub prompt: String,
    pub start_url: Option<String>,
    pub limits: Limits,
    pub policy_profile: String,
    pub model_profile: String,
}

/// Why a task failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FailureKind {
    StepBudgetExceeded,
    TimeBudgetExceeded,
    CostBudgetExceeded,
    BrowserCrashed {
        detail: String,
    },
    LlmError {
        detail: String,
    },
    Refused,
    MaxTokens,
    JudgeRejected {
        feedback: String,
    },
    Cancelled,
    /// The process running the task stopped (a server restart).
    Interrupted {
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    Succeeded,
    Failed { reason: FailureKind },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_serialize_seconds() {
        let json = serde_json::to_value(Limits::default()).unwrap();
        assert_eq!(json["max_duration"], 900);
        let back: Limits = serde_json::from_value(json).unwrap();
        assert_eq!(back, Limits::default());
    }
}
