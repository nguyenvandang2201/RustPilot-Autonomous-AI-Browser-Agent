//! A scripted language model: each turn is a closure that sees the results of the last turn.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rp_core::{ToolCall, ToolOutcome};
use rp_llm::{
    AssistantTurn, LlmError, LlmProvider, LlmSession, SessionSetup, StopReason, StructuredRequest,
    Usage,
};
use serde_json::{Value, json};

/// What a scripted turn can look at.
pub struct View<'a> {
    /// 0 for the first turn.
    pub turn: usize,
    pub task: &'a str,
    /// Results of the previous turn's calls.
    pub results: &'a [ToolOutcome],
    /// Operator notes and user messages pushed since the previous turn.
    pub notes: &'a [String],
}

impl View<'_> {
    /// All result text of the previous turn.
    #[must_use]
    pub fn text(&self) -> String {
        self.results
            .iter()
            .map(ToolOutcome::joined_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The reference on the first line of the previous results that contains `needle`.
    #[must_use]
    pub fn ref_of(&self, needle: &str) -> Option<String> {
        find_ref(&self.text(), needle)
    }
}

/// The reference (`ref_N`) on the first line of `text` that contains `needle`.
#[must_use]
pub fn find_ref(text: &str, needle: &str) -> Option<String> {
    let line = text
        .lines()
        .find(|l| l.contains(needle) && l.contains("[ref_"))?;
    let start = line.rfind("[ref_")? + 1;
    let end = start + line[start..].find(']')?;
    Some(line[start..end].to_owned())
}

pub type Step = Box<dyn FnMut(&View<'_>) -> AssistantTurn + Send>;

/// A turn that calls browser members, in order.
#[must_use]
pub fn calls(list: Vec<(&str, Value)>) -> AssistantTurn {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let tool_calls = list
        .into_iter()
        .map(|(name, input)| ToolCall {
            id: format!(
                "toolu_{}",
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ),
            toolset: rp_llm::tools::is_browser_member(name).then(|| "browser".to_owned()),
            name: name.to_owned(),
            input,
        })
        .collect();
    AssistantTurn {
        text: String::new(),
        thinking: vec![],
        tool_calls,
        stop: StopReason::ToolUse,
        usage: Usage::default(),
        model: "scripted".into(),
        fell_back: false,
        compacted: false,
    }
}

/// A final answer.
#[must_use]
pub fn answer(text: &str) -> AssistantTurn {
    AssistantTurn {
        text: text.to_owned(),
        thinking: vec![],
        tool_calls: vec![],
        stop: StopReason::EndTurn,
        usage: Usage::default(),
        model: "scripted".into(),
        fell_back: false,
        compacted: false,
    }
}

/// A turn with another stop reason (refusal, max tokens).
#[must_use]
pub fn stopped(stop: StopReason) -> AssistantTurn {
    AssistantTurn { stop, ..answer("") }
}

/// Plays the steps in order; after the last one, every turn is an error.
pub struct ScriptedProvider {
    steps: Arc<Mutex<VecDeque<Step>>>,
    structured: Arc<Mutex<VecDeque<Value>>>,
    errors: Arc<Mutex<VecDeque<LlmError>>>,
    /// The setups sessions were started with (system prompt, task, tools).
    pub setups: Arc<Mutex<Vec<SessionSetup>>>,
    /// Every `structured` request (judge, planner, helpers), in order.
    pub requests: Arc<Mutex<Vec<StructuredRequest>>>,
}

impl ScriptedProvider {
    #[must_use]
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: Arc::new(Mutex::new(steps.into())),
            structured: Arc::new(Mutex::new(VecDeque::new())),
            errors: Arc::new(Mutex::new(VecDeque::new())),
            setups: Arc::new(Mutex::new(Vec::new())),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Errors returned by the next turns before the script goes on (one per turn).
    #[must_use]
    pub fn with_turn_errors(self, errors: Vec<LlmError>) -> Self {
        if let Ok(mut q) = self.errors.lock() {
            q.extend(errors);
        }
        self
    }

    /// The prompts of the `structured` requests so far.
    #[must_use]
    pub fn structured_prompts(&self) -> Vec<String> {
        self.requests
            .lock()
            .map(|r| r.iter().map(|q| q.prompt.clone()).collect())
            .unwrap_or_default()
    }

    /// Answers for `structured` requests (judge, planner, helpers), in order.
    #[must_use]
    pub fn with_structured(self, answers: Vec<Value>) -> Self {
        if let Ok(mut q) = self.structured.lock() {
            q.extend(answers);
        }
        self
    }
}

/// Builds a step from a closure.
pub fn step(f: impl FnMut(&View<'_>) -> AssistantTurn + Send + 'static) -> Step {
    Box::new(f)
}

/// A step that ignores what it sees.
pub fn fixed(turn: AssistantTurn) -> Step {
    Box::new(move |_| turn.clone())
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start(&self, setup: SessionSetup) -> Result<Box<dyn LlmSession>, LlmError> {
        let task = setup.task.clone();
        if let Ok(mut s) = self.setups.lock() {
            s.push(setup);
        }
        Ok(Box::new(ScriptedSession {
            steps: Arc::clone(&self.steps),
            errors: Arc::clone(&self.errors),
            task,
            turn: 0,
            results: Vec::new(),
            notes: Vec::new(),
            log: vec![],
            delay: std::time::Duration::ZERO,
        }))
    }

    async fn structured(&self, request: StructuredRequest) -> Result<(Value, Usage), LlmError> {
        if let Ok(mut r) = self.requests.lock() {
            r.push(request);
        }
        let next = self.structured.lock().ok().and_then(|mut q| q.pop_front());
        next.map(|v| (v, Usage::default()))
            .ok_or_else(|| LlmError::Api("the script has no structured answer left".into()))
    }
}

struct ScriptedSession {
    steps: Arc<Mutex<VecDeque<Step>>>,
    errors: Arc<Mutex<VecDeque<LlmError>>>,
    task: String,
    turn: usize,
    results: Vec<ToolOutcome>,
    notes: Vec<String>,
    log: Vec<Value>,
    /// Waited before each turn (a model takes time; fan-out tests measure it).
    delay: std::time::Duration,
}

#[async_trait]
impl LlmSession for ScriptedSession {
    async fn next_turn(&mut self) -> Result<AssistantTurn, LlmError> {
        if let Some(e) = self.errors.lock().ok().and_then(|mut q| q.pop_front()) {
            return Err(e);
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let step = self.steps.lock().ok().and_then(|mut q| q.pop_front());
        let Some(mut step) = step else {
            return Err(LlmError::Api(format!(
                "the script has no turn {}",
                self.turn + 1
            )));
        };
        let view = View {
            turn: self.turn,
            task: &self.task,
            results: &self.results,
            notes: &self.notes,
        };
        let turn = step(&view);
        self.turn += 1;
        self.results.clear();
        self.notes.clear();
        self.log.push(json!({ "role": "assistant", "turn": turn }));
        Ok(turn)
    }

    fn push_tool_results(&mut self, outcomes: &[ToolOutcome]) {
        self.results.extend_from_slice(outcomes);
        self.log
            .push(json!({ "role": "tool_results", "results": outcomes }));
    }

    fn push_system(&mut self, text: &str) {
        self.notes.push(text.to_owned());
        self.log.push(json!({ "role": "system", "content": text }));
    }

    fn push_user(&mut self, text: &str) {
        self.notes.push(text.to_owned());
        self.log.push(json!({ "role": "user", "content": text }));
    }

    fn transcript(&self) -> Value {
        json!({ "task": self.task, "messages": self.log })
    }
}

type Route = dyn Fn(&SessionSetup) -> Vec<Step> + Send + Sync;
type Answer = dyn Fn(&StructuredRequest) -> Option<Value> + Send + Sync;

/// Like [`ScriptedProvider`] for many agents at once: every session gets its own steps from
/// `route` (which sees the session's task and tools), and structured requests are answered
/// by a closure, so parallel sub-agents do not race for one shared script.
pub struct RoutedProvider {
    route: Box<Route>,
    answer: Box<Answer>,
    delay: std::time::Duration,
    pub setups: Arc<Mutex<Vec<SessionSetup>>>,
    pub requests: Arc<Mutex<Vec<StructuredRequest>>>,
}

impl RoutedProvider {
    #[must_use]
    pub fn new(route: impl Fn(&SessionSetup) -> Vec<Step> + Send + Sync + 'static) -> Self {
        Self {
            route: Box::new(route),
            answer: Box::new(|_| None),
            delay: std::time::Duration::ZERO,
            setups: Arc::new(Mutex::new(Vec::new())),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Answers `structured` requests; `None` makes the request fail.
    #[must_use]
    pub fn with_answers(
        mut self,
        answer: impl Fn(&StructuredRequest) -> Option<Value> + Send + Sync + 'static,
    ) -> Self {
        self.answer = Box::new(answer);
        self
    }

    /// Time every turn and structured answer takes.
    #[must_use]
    pub fn with_delay(mut self, delay: std::time::Duration) -> Self {
        self.delay = delay;
        self
    }

    /// The tasks of the sessions started so far.
    #[must_use]
    pub fn tasks(&self) -> Vec<String> {
        self.setups
            .lock()
            .map(|s| s.iter().map(|x| x.task.clone()).collect())
            .unwrap_or_default()
    }
}

#[async_trait]
impl LlmProvider for RoutedProvider {
    fn name(&self) -> &str {
        "routed"
    }

    fn start(&self, setup: SessionSetup) -> Result<Box<dyn LlmSession>, LlmError> {
        let steps = (self.route)(&setup);
        let task = setup.task.clone();
        if let Ok(mut s) = self.setups.lock() {
            s.push(setup);
        }
        Ok(Box::new(ScriptedSession {
            steps: Arc::new(Mutex::new(steps.into())),
            errors: Arc::new(Mutex::new(VecDeque::new())),
            task,
            turn: 0,
            results: Vec::new(),
            notes: Vec::new(),
            log: vec![],
            delay: self.delay,
        }))
    }

    async fn structured(&self, request: StructuredRequest) -> Result<(Value, Usage), LlmError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let answer = (self.answer)(&request);
        if let Ok(mut r) = self.requests.lock() {
            r.push(request);
        }
        answer
            .map(|v| (v, Usage::default()))
            .ok_or_else(|| LlmError::Api("no scripted answer for this request".into()))
    }
}
