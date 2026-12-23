//! The research plan: the question split into sub-questions, each with search terms and the
//! kind of source to look for.

use rp_llm::{LlmProvider, ModelSettings, StructuredRequest, Usage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubQuestion {
    pub question: String,
    /// Search terms to type into a search page.
    pub keywords: Vec<String>,
    /// The kind of source that answers it best, such as "official statistics".
    pub source_kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResearchPlan {
    pub subquestions: Vec<SubQuestion>,
}

/// The plan's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanLimits {
    pub max_subquestions: usize,
    pub max_keywords: usize,
}

impl Default for PlanLimits {
    fn default() -> Self {
        Self {
            max_subquestions: 4,
            max_keywords: 5,
        }
    }
}

#[must_use]
pub fn plan_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "subquestions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": { "type": "string" },
                        "keywords": { "type": "array", "items": { "type": "string" } },
                        "source_kind": { "type": "string" }
                    },
                    "required": ["question", "keywords", "source_kind"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["subquestions"],
        "additionalProperties": false
    })
}

const SYSTEM: &str = "You plan web research. Split the question into the fewest \
sub-questions that can each be answered from one or two web pages and that together answer \
it; a simple question stays one sub-question. For each give search terms (short, as a person \
would type them, in the language the sources are likely written in) and the kind of source \
that answers it best (for example: official statistics, company website, encyclopedia, news). \
Write the sub-questions in the language of the question.";

/// What [`make_plan`] produced.
#[derive(Debug, Clone)]
pub struct PlanOutcome {
    pub plan: ResearchPlan,
    pub usage: Usage,
    /// Set when the question itself became the only sub-question, and why.
    pub fallback: Option<String>,
}

/// The question as its only sub-question, its longer words as keywords.
#[must_use]
pub fn single_plan(question: &str) -> ResearchPlan {
    ResearchPlan {
        subquestions: vec![SubQuestion {
            question: question.trim().to_owned(),
            keywords: vec![question.trim().to_owned()],
            source_kind: "any".into(),
        }],
    }
}

fn clean(value: &Value, limits: PlanLimits) -> Option<ResearchPlan> {
    let mut subs = Vec::new();
    for s in value["subquestions"].as_array()? {
        let q = s["question"].as_str()?.trim();
        if q.is_empty() || subs.iter().any(|x: &SubQuestion| x.question == q) {
            continue;
        }
        let mut keywords: Vec<String> = s["keywords"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|k| k.trim().chars().take(120).collect::<String>())
            .filter(|k| !k.is_empty())
            .collect();
        keywords.dedup();
        keywords.truncate(limits.max_keywords);
        if keywords.is_empty() {
            keywords.push(q.to_owned());
        }
        subs.push(SubQuestion {
            question: q.chars().take(300).collect(),
            keywords,
            source_kind: s["source_kind"].as_str().unwrap_or("any").trim().to_owned(),
        });
        if subs.len() == limits.max_subquestions {
            break;
        }
    }
    (!subs.is_empty()).then_some(ResearchPlan { subquestions: subs })
}

/// Asks the model for a plan. Falls back to [`single_plan`] when the call fails or the
/// answer has no usable sub-question.
pub async fn make_plan(
    llm: &dyn LlmProvider,
    settings: &ModelSettings,
    question: &str,
    limits: PlanLimits,
) -> PlanOutcome {
    let request = StructuredRequest {
        system: SYSTEM.into(),
        prompt: format!(
            "Question: {question}\n\nAt most {} sub-questions and {} search terms each.",
            limits.max_subquestions, limits.max_keywords
        ),
        schema: plan_schema(),
        settings: settings.clone(),
    };
    match llm.structured(request).await {
        Ok((value, usage)) => match clean(&value, limits) {
            Some(plan) => PlanOutcome {
                plan,
                usage,
                fallback: None,
            },
            None => PlanOutcome {
                plan: single_plan(question),
                usage,
                fallback: Some("the plan had no sub-question".into()),
            },
        },
        Err(e) => PlanOutcome {
            plan: single_plan(question),
            usage: Usage::default(),
            fallback: Some(format!("planning failed: {e}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_the_model_plan() {
        let limits = PlanLimits {
            max_subquestions: 2,
            max_keywords: 2,
        };
        let v = json!({"subquestions": [
            {"question": " Dân số Lanh Hải? ", "keywords": ["dân số Lanh Hải", "", "Lanh Hải population", "x"], "source_kind": "official statistics"},
            {"question": "Dân số Lanh Hải?", "keywords": [], "source_kind": "any"},
            {"question": "Diện tích?", "keywords": [], "source_kind": "encyclopedia"},
            {"question": "Third", "keywords": [], "source_kind": "news"}
        ]});
        let plan = clean(&v, limits).unwrap();
        assert_eq!(plan.subquestions.len(), 2);
        assert_eq!(plan.subquestions[0].question, "Dân số Lanh Hải?");
        assert_eq!(
            plan.subquestions[0].keywords,
            vec!["dân số Lanh Hải", "Lanh Hải population"]
        );
        assert_eq!(plan.subquestions[1].keywords, vec!["Diện tích?"]);
        assert!(clean(&json!({"subquestions": []}), limits).is_none());
        assert!(clean(&json!({}), limits).is_none());
    }
}
