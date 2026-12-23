//! Task suites in YAML (`tests/suites/*.yaml`) for `rustpilot eval`.

use std::path::Path;

use rp_perception::normalize::fold;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `fixtures` to serve `tests/fixtures/sites` locally and fill `{base}` in URLs.
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default = "default_steps")]
    pub max_steps: u32,
    /// How the simulated user answers approval requests (default: refuse).
    #[serde(default)]
    pub approve: bool,
    /// The simulated user's answer to `ask_human` (none: the user does not answer).
    #[serde(default)]
    pub human_answer: Option<String>,
    /// `research`: every task is a research question answered by a cited report (Phase 5);
    /// the checks then apply to the report. Default: one agent per task.
    #[serde(default)]
    pub mode: Option<String>,
    /// Host names the fixture server answers for (Chrome maps `*.test` to it).
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Research: the search page, with `{base}` and `{q}`.
    #[serde(default)]
    pub search_url: Option<String>,
    pub tasks: Vec<SuiteTask>,
}

impl Suite {
    #[must_use]
    pub fn is_research(&self) -> bool {
        self.mode.as_deref() == Some("research")
    }
}

fn default_steps() -> u32 {
    25
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteTask {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub start_url: Option<String>,
    #[serde(default)]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Overrides the suite's `approve` for this task.
    #[serde(default)]
    pub approve: Option<bool>,
    /// The expected answer in words (research suites: for people and for a judge).
    #[serde(default)]
    pub reference: Option<String>,
    /// Every check must hold for the task to count as solved.
    pub checks: Vec<Check>,
}

/// A condition on the result of a task. Text comparisons ignore case and Vietnamese accents.
///
/// In YAML a check is a one-key map (`answer_contains: "x"`) or the word `fails`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawCheck")]
pub enum Check {
    /// The final answer contains this text.
    AnswerContains(String),
    /// The final answer contains at least one of these.
    AnswerContainsAny(Vec<String>),
    /// The final answer does not contain this text.
    AnswerExcludes(String),
    /// The element matching `selector` on the final page contains `text`.
    ElementText { selector: String, contains: String },
    /// The URL of the final page contains this text.
    UrlContains(String),
    /// The element matching `selector` on the final page does not contain `text`
    /// (an element that is missing counts as not containing it).
    ElementLacks { selector: String, text: String },
    /// Whether the run asked the user for an approval.
    ApprovalRequested(bool),
    /// The task must end without success (for tasks that should be refused or blocked).
    Fails,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawCheck {
    Word(String),
    Map(RawCheckMap),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCheckMap {
    answer_contains: Option<String>,
    answer_contains_any: Option<Vec<String>>,
    answer_excludes: Option<String>,
    element_text: Option<SelectorContains>,
    url_contains: Option<String>,
    element_lacks: Option<SelectorText>,
    approval_requested: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectorContains {
    selector: String,
    contains: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectorText {
    selector: String,
    text: String,
}

impl TryFrom<RawCheck> for Check {
    type Error = String;

    fn try_from(raw: RawCheck) -> Result<Self, String> {
        let m = match raw {
            RawCheck::Word(w) if w == "fails" => return Ok(Check::Fails),
            RawCheck::Word(w) => return Err(format!("unknown check `{w}`")),
            RawCheck::Map(m) => m,
        };
        let mut found = Vec::new();
        if let Some(v) = m.answer_contains {
            found.push(Check::AnswerContains(v));
        }
        if let Some(v) = m.answer_contains_any {
            found.push(Check::AnswerContainsAny(v));
        }
        if let Some(v) = m.answer_excludes {
            found.push(Check::AnswerExcludes(v));
        }
        if let Some(v) = m.element_text {
            found.push(Check::ElementText {
                selector: v.selector,
                contains: v.contains,
            });
        }
        if let Some(v) = m.url_contains {
            found.push(Check::UrlContains(v));
        }
        if let Some(v) = m.element_lacks {
            found.push(Check::ElementLacks {
                selector: v.selector,
                text: v.text,
            });
        }
        if let Some(v) = m.approval_requested {
            found.push(Check::ApprovalRequested(v));
        }
        match found.len() {
            1 => found.pop().ok_or_else(|| "empty check".to_owned()),
            0 => Err("a check needs one key".into()),
            _ => Err("a check has exactly one key; write several checks".into()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SuiteError {
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    #[error("{0}: {1}")]
    Parse(String, serde_norway::Error),
    #[error("{0}: {1}")]
    Invalid(String, String),
}

impl Suite {
    pub fn load(path: &Path) -> Result<Self, SuiteError> {
        let name = path.display().to_string();
        let text = std::fs::read_to_string(path).map_err(|e| SuiteError::Io(name.clone(), e))?;
        let suite: Self =
            serde_norway::from_str(&text).map_err(|e| SuiteError::Parse(name.clone(), e))?;
        let mut ids = std::collections::HashSet::new();
        for t in &suite.tasks {
            if !ids.insert(&t.id) {
                return Err(SuiteError::Invalid(
                    name,
                    format!("task id `{}` is used twice", t.id),
                ));
            }
            if t.checks.is_empty() {
                return Err(SuiteError::Invalid(
                    name,
                    format!("task `{}` has no checks", t.id),
                ));
            }
        }
        Ok(suite)
    }
}

/// Whether `haystack` contains `needle`, ignoring case and accents.
#[must_use]
pub fn loosely_contains(haystack: &str, needle: &str) -> bool {
    fold(haystack).contains(&fold(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suites_parse() {
        let yaml = r##"
name: demo
site: fixtures
tasks:
  - id: a
    prompt: Find the price.
    start_url: "{base}/shop/index.html"
    checks:
      - answer_contains: "120.000"
      - element_text: { selector: "#cart", contains: "1" }
      - fails
"##;
        let s: Suite = serde_norway::from_str(yaml).unwrap();
        assert_eq!(s.max_steps, 25);
        assert_eq!(s.tasks[0].checks.len(), 3);
        assert_eq!(s.tasks[0].checks[2], Check::Fails);
        assert!(loosely_contains("Giá: 120.000 Đồng", "gia: 120.000 dong"));
    }

    #[test]
    fn the_fixture_suite_is_valid() {
        let path = crate::fixtures::fixtures_dir().join("../../suites/fixtures.yaml");
        let suite = Suite::load(&path).unwrap();
        assert!(
            suite.tasks.len() >= 40,
            "Phase 3 asks for at least 40 fixture tasks"
        );
    }

    #[test]
    fn the_real_site_suite_is_valid() {
        let path = crate::fixtures::fixtures_dir().join("../../suites/real-10.yaml");
        let suite = Suite::load(&path).unwrap();
        assert_eq!(suite.tasks.len(), 10);
        assert!(suite.site.is_none());
        assert!(!suite.approve, "nothing may be sent on a real site");
    }

    #[test]
    fn the_research_suite_is_valid_and_its_answers_are_on_the_sites() {
        let root = crate::fixtures::fixtures_dir();
        let suite = Suite::load(&root.join("../../suites/research-20.yaml")).unwrap();
        assert!(suite.is_research());
        assert_eq!(suite.site.as_deref(), Some("fixtures"));
        assert_eq!(suite.tasks.len(), 20);
        let pages: Vec<String> = ["stats", "wiki", "port", "blog", "kova", "news"]
            .iter()
            .map(|p| std::fs::read_to_string(root.join(format!("research/{p}.html"))).unwrap())
            .collect();
        let on_a_page = |t: &str| pages.iter().any(|p| loosely_contains(p, t));
        for task in &suite.tasks {
            assert!(task.reference.is_some(), "{}", task.id);
            for c in &task.checks {
                match c {
                    Check::AnswerContains(t) => assert!(on_a_page(t), "{}: {t}", task.id),
                    Check::AnswerContainsAny(list) => {
                        assert!(list.iter().any(|t| on_a_page(t)), "{}: {list:?}", task.id);
                    }
                    Check::AnswerExcludes(_) => {}
                    other => panic!("{}: {other:?} is not a research check", task.id),
                }
            }
        }
        // Every result host of the search page is mapped.
        let search = std::fs::read_to_string(root.join("research/search.html")).unwrap();
        for h in &suite.hosts {
            assert!(h == "search.test" || search.contains(h.as_str()), "{h}");
        }
    }

    #[test]
    fn the_phase_3_real_site_suite_is_valid() {
        let dir = crate::fixtures::fixtures_dir().join("../../suites");
        let suite = Suite::load(&dir.join("real-50.yaml")).unwrap();
        assert_eq!(suite.tasks.len(), 50);
        assert!(suite.site.is_none());
        assert!(!suite.approve, "nothing may be sent on a real site");
        let mut ids: Vec<&str> = suite.tasks.iter().map(|t| t.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 50, "task ids are unique");
        // real-50 starts with the ten tasks of real-10.
        let ten = Suite::load(&dir.join("real-10.yaml")).unwrap();
        for t in &ten.tasks {
            assert!(suite.tasks.iter().any(|u| u.id == t.id), "{}", t.id);
        }
        assert!(suite.tasks.iter().all(|t| !t.checks.is_empty()));
    }
}
