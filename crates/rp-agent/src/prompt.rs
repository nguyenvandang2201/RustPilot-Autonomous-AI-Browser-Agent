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

/// The first user message.
pub fn task_prompt(
    prompt: &str,
    start_url: Option<&str>,
    start_error: Option<&str>,
    max_steps: u32,
) -> Result<String, PromptError> {
    render(
        "task",
        TASK,
        context! { prompt, start_url, start_error, max_steps },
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
        let t = task_prompt("Tìm giá", Some("https://x.test/"), None, 40).unwrap();
        assert!(t.contains("<task>\nTìm giá\n</task>"), "{t}");
        assert!(t.contains("already opened https://x.test/."), "{t}");
        assert!(t.contains("40 turns"));
        let t = task_prompt("p", Some("https://x.test/"), Some("timeout"), 5).unwrap();
        assert!(t.contains("loading it failed: timeout"), "{t}");
    }
}
