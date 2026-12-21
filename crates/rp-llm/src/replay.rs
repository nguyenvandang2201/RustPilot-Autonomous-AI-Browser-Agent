//! Record and replay of LLM turns ("cassettes"), so a run can be repeated without the API.
//!
//! A cassette is a JSON Lines file. Each line holds one model answer and a hash of everything
//! the harness sent before it. On replay a different hash means the run took another path:
//! strict mode stops there, lenient mode logs it and goes on.

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rp_core::{ContentBlock, ToolOutcome};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::types::{
    AssistantTurn, LlmError, LlmProvider, LlmSession, SessionSetup, StructuredRequest, Usage,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Entry {
    Turn {
        input_hash: String,
        turn: AssistantTurn,
    },
    Structured {
        input_hash: String,
        value: Value,
        usage: Usage,
    },
}

/// Replaces the port of local URLs, which changes from run to run.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = ["127.0.0.1:", "localhost:"]
        .iter()
        .filter_map(|p| rest.find(p).map(|i| (i, p.len())))
        .min()
        .map(|(i, len)| i + len)
    {
        out.push_str(&rest[..i]);
        let digits = rest[i..].chars().take_while(char::is_ascii_digit).count();
        out.push_str(if digits > 0 { "PORT" } else { "" });
        rest = &rest[i + digits..];
    }
    out.push_str(rest);
    out
}

fn outcome_text(o: &ToolOutcome) -> String {
    let mut t = String::new();
    for b in &o.content {
        match b {
            ContentBlock::Text { text } => t.push_str(text),
            // Screenshots differ in their bytes between runs of the same page.
            ContentBlock::Image { .. } => t.push_str("[image]"),
        }
        t.push('\n');
    }
    if let Some(s) = &o.browser_state {
        t.push_str(&json!(s).to_string());
    }
    format!("{}|{}|{}", o.call_id, o.is_error, normalize(&t))
}

#[derive(Clone, Default)]
struct InputHash(Sha256);

impl InputHash {
    fn feed(&mut self, kind: &str, text: &str) {
        self.0.update(kind.as_bytes());
        self.0.update([0]);
        self.0.update(normalize(text).as_bytes());
        self.0.update([0]);
    }

    fn hex(&self) -> String {
        self.0
            .clone()
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

fn setup_hash(setup: &SessionSetup) -> InputHash {
    let mut h = InputHash::default();
    h.feed("system", &setup.system);
    h.feed("task", &setup.task);
    h.feed("model", &setup.settings.model);
    h
}

fn structured_hash(r: &StructuredRequest) -> String {
    let mut h = InputHash::default();
    h.feed("system", &r.system);
    h.feed("prompt", &r.prompt);
    h.feed("schema", &r.schema.to_string());
    h.hex()
}

/// Wraps a provider and appends every answer to a cassette file.
pub struct RecordingProvider {
    inner: Arc<dyn LlmProvider>,
    file: Arc<Mutex<std::fs::File>>,
}

impl RecordingProvider {
    pub fn create(inner: Arc<dyn LlmProvider>, path: &Path) -> Result<Self, LlmError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| LlmError::Replay(e.to_string()))?;
        }
        let file = std::fs::File::create(path)
            .map_err(|e| LlmError::Replay(format!("{}: {e}", path.display())))?;
        Ok(Self {
            inner,
            file: Arc::new(Mutex::new(file)),
        })
    }
}

fn append(file: &Mutex<std::fs::File>, entry: &Entry) {
    let Ok(line) = serde_json::to_string(entry) else {
        return;
    };
    if let Ok(mut f) = file.lock()
        && let Err(e) = writeln!(f, "{line}")
    {
        tracing::warn!("could not write the cassette: {e}");
    }
}

#[async_trait]
impl LlmProvider for RecordingProvider {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn start(&self, setup: SessionSetup) -> Result<Box<dyn LlmSession>, LlmError> {
        let hash = setup_hash(&setup);
        let inner = self.inner.start(setup)?;
        Ok(Box::new(RecordingSession {
            inner,
            hash,
            file: Arc::clone(&self.file),
        }))
    }

    async fn structured(&self, request: StructuredRequest) -> Result<(Value, Usage), LlmError> {
        let input_hash = structured_hash(&request);
        let (value, usage) = self.inner.structured(request).await?;
        append(
            &self.file,
            &Entry::Structured {
                input_hash,
                value: value.clone(),
                usage,
            },
        );
        Ok((value, usage))
    }
}

struct RecordingSession {
    inner: Box<dyn LlmSession>,
    hash: InputHash,
    file: Arc<Mutex<std::fs::File>>,
}

#[async_trait]
impl LlmSession for RecordingSession {
    async fn next_turn(&mut self) -> Result<AssistantTurn, LlmError> {
        let input_hash = self.hash.hex();
        let turn = self.inner.next_turn().await?;
        self.hash.feed("turn", &json!(turn.tool_calls).to_string());
        append(
            &self.file,
            &Entry::Turn {
                input_hash,
                turn: turn.clone(),
            },
        );
        Ok(turn)
    }

    fn push_tool_results(&mut self, outcomes: &[ToolOutcome]) {
        for o in outcomes {
            self.hash.feed("result", &outcome_text(o));
        }
        self.inner.push_tool_results(outcomes);
    }

    fn push_system(&mut self, text: &str) {
        self.hash.feed("system", text);
        self.inner.push_system(text);
    }

    fn push_user(&mut self, text: &str) {
        self.hash.feed("user", text);
        self.inner.push_user(text);
    }

    fn transcript(&self) -> Value {
        self.inner.transcript()
    }
}

/// Plays a cassette back instead of calling a model.
pub struct ReplayProvider {
    entries: Arc<Mutex<VecDeque<Entry>>>,
    strict: bool,
    path: PathBuf,
}

impl ReplayProvider {
    pub fn load(path: &Path, strict: bool) -> Result<Self, LlmError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| LlmError::Replay(format!("{}: {e}", path.display())))?;
        let mut entries = VecDeque::new();
        for (i, line) in text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let e: Entry = serde_json::from_str(line)
                .map_err(|e| LlmError::Replay(format!("{} line {}: {e}", path.display(), i + 1)))?;
            entries.push_back(e);
        }
        Ok(Self {
            entries: Arc::new(Mutex::new(entries)),
            strict,
            path: path.to_owned(),
        })
    }
}

fn check(strict: bool, recorded: &str, now: &str, what: &str) -> Result<(), LlmError> {
    if recorded == now {
        return Ok(());
    }
    let msg = format!("the run left the recorded path before {what}");
    if strict {
        Err(LlmError::Replay(msg))
    } else {
        tracing::warn!("{msg}");
        Ok(())
    }
}

#[async_trait]
impl LlmProvider for ReplayProvider {
    fn name(&self) -> &str {
        "replay"
    }

    fn start(&self, setup: SessionSetup) -> Result<Box<dyn LlmSession>, LlmError> {
        Ok(Box::new(ReplaySession {
            entries: Arc::clone(&self.entries),
            strict: self.strict,
            hash: setup_hash(&setup),
            inputs: vec![json!({ "role": "user", "content": setup.task })],
            turns: 0,
            path: self.path.clone(),
        }))
    }

    async fn structured(&self, request: StructuredRequest) -> Result<(Value, Usage), LlmError> {
        let now = structured_hash(&request);
        let mut q = self
            .entries
            .lock()
            .map_err(|_| LlmError::Replay("poisoned".into()))?;
        match q.pop_front() {
            Some(Entry::Structured {
                input_hash,
                value,
                usage,
            }) => {
                check(self.strict, &input_hash, &now, "a structured request")?;
                Ok((value, usage))
            }
            Some(other) => {
                q.push_front(other);
                Err(LlmError::Replay(
                    "the cassette has a turn where a structured request was made".into(),
                ))
            }
            None => Err(LlmError::Replay(format!(
                "{} has no more entries",
                self.path.display()
            ))),
        }
    }
}

struct ReplaySession {
    entries: Arc<Mutex<VecDeque<Entry>>>,
    strict: bool,
    hash: InputHash,
    inputs: Vec<Value>,
    turns: usize,
    path: PathBuf,
}

#[async_trait]
impl LlmSession for ReplaySession {
    async fn next_turn(&mut self) -> Result<AssistantTurn, LlmError> {
        let now = self.hash.hex();
        self.turns += 1;
        let entry = {
            let mut q = self
                .entries
                .lock()
                .map_err(|_| LlmError::Replay("poisoned".into()))?;
            match q.pop_front() {
                Some(Entry::Turn { input_hash, turn }) => Some((input_hash, turn)),
                Some(other) => {
                    q.push_front(other);
                    None
                }
                None => None,
            }
        };
        let Some((input_hash, turn)) = entry else {
            return Err(LlmError::Replay(format!(
                "{} has no recorded turn {}",
                self.path.display(),
                self.turns
            )));
        };
        check(
            self.strict,
            &input_hash,
            &now,
            &format!("turn {}", self.turns),
        )?;
        self.hash.feed("turn", &json!(turn.tool_calls).to_string());
        self.inputs
            .push(json!({ "role": "assistant", "turn": turn }));
        Ok(turn)
    }

    fn push_tool_results(&mut self, outcomes: &[ToolOutcome]) {
        for o in outcomes {
            self.hash.feed("result", &outcome_text(o));
        }
        self.inputs
            .push(json!({ "role": "tool_results", "results": outcomes }));
    }

    fn push_system(&mut self, text: &str) {
        self.hash.feed("system", text);
        self.inputs
            .push(json!({ "role": "system", "content": text }));
    }

    fn push_user(&mut self, text: &str) {
        self.hash.feed("user", text);
        self.inputs.push(json!({ "role": "user", "content": text }));
    }

    fn transcript(&self) -> Value {
        json!({ "replay": self.path.display().to_string(), "messages": self.inputs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_ports_do_not_change_the_hash() {
        assert_eq!(
            normalize("http://127.0.0.1:41234/lab and localhost:80"),
            "http://127.0.0.1:PORT/lab and localhost:PORT"
        );
        assert_eq!(normalize("no url"), "no url");
        assert_eq!(normalize("127.0.0.1:"), "127.0.0.1:");
    }
}
