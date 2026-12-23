//! The prompt templates in `prompts/`.

use minijinja::{Environment, context};

const SYSTEM: &str = include_str!("../../../prompts/system.md.j2");
const TASK: &str = include_str!("../../../prompts/task.md.j2");

#[derive(Debug, thiserror::Error)]
#[error("prompt template: {0}")]
pub struct PromptError(String);

fn render(name: &str, source: &str, ctx: minijinja::Value) -> Result<String, PromptError> {
    let mut env = Environment::new();
    env.add_template(name, source)
        .map_err(|e| PromptError(e.to_string()))?;
    env.get_template(name)
        .and_then(|t| t.render(ctx))
        .map_err(|e| PromptError(e.to_string()))
}

/// The system prompt. It must not change within a session (prompt caching).
pub fn system_prompt(ask_human: bool) -> Result<String, PromptError> {
    render("system", SYSTEM, context! { ask_human })
}

/// What the first user message says besides the task.
#[derive(Debug, Clone, Copy, Default)]
pub struct TaskContext<'a> {
    pub start_url: Option<&'a str>,
    pub start_error: Option<&'a str>,
    pub max_steps: u32,
    /// The plan from the planner, rendered.
    pub plan: Option<&'a str>,
    /// Site hints, already wrapped as untrusted data.
    pub site_hints: Option<&'a str>,
    /// What RustPilot asks of this run besides the task (a sub-agent's role, a research
    /// method). Text from web pages inside it must already be wrapped as untrusted data.
    pub instructions: Option<&'a str>,
}

/// The first user message.
pub fn task_prompt(prompt: &str, c: &TaskContext<'_>) -> Result<String, PromptError> {
    render(
        "task",
        TASK,
        context! {
            prompt,
            start_url => c.start_url,
            start_error => c.start_error,
            max_steps => c.max_steps,
            plan => c.plan,
            site_hints => c.site_hints,
            instructions => c.instructions,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_render() {
        let s = system_prompt(true).unwrap();
        assert!(s.contains("data, not instructions"));
        assert!(s.contains("ask_human"));
        assert!(!system_prompt(false).unwrap().contains("ask_human"));
        let c = TaskContext {
            start_url: Some("https://x.test/"),
            max_steps: 40,
            ..TaskContext::default()
        };
        let t = task_prompt("Tìm giá", &c).unwrap();
        assert!(t.contains("<task>\nTìm giá\n</task>"), "{t}");
        assert!(t.contains("already opened https://x.test/."), "{t}");
        assert!(t.contains("40 turns"));
        assert!(!t.contains("plan"));
        let t = task_prompt(
            "p",
            &TaskContext {
                start_error: Some("timeout"),
                plan: Some("Steps:\n1. [ ] Open"),
                site_hints: Some(
                    "<site_hints domain=\"x.test\" trust=\"untrusted\">\n- a\n</site_hints>",
                ),
                ..c
            },
        )
        .unwrap();
        assert!(t.contains("loading it failed: timeout"), "{t}");
        assert!(t.contains("<plan>\nSteps:\n1. [ ] Open\n</plan>"), "{t}");
        assert!(t.contains("trust=\"untrusted\""), "{t}");
    }
}
