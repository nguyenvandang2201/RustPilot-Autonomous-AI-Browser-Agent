//! The trace of a run: `runs/<task_id>/events.jsonl`, `screenshots/step_NNN.jpg` and a
//! redacted `transcript.json`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rp_core::{EventEnvelope, TaskId};
use serde_json::Value;

/// Receives every event of a run.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &EventEnvelope);
}

/// Replaces secrets the run typed (passwords) and anything that looks like a credential.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    pub fn add_secret(&mut self, value: &str) {
        let v = value.trim();
        // Very short values would mask ordinary words.
        if v.chars().count() >= 3 && !self.secrets.iter().any(|s| s == v) {
            self.secrets.push(v.to_owned());
        }
    }

    /// `value` with every secret masked in its strings.
    #[must_use]
    pub fn scrub<T: serde::Serialize + serde::de::DeserializeOwned>(&self, value: T) -> T {
        let Ok(json) = serde_json::to_string(&value) else {
            return value;
        };
        let clean = self.apply(&json);
        if clean == json {
            return value;
        }
        match serde_json::from_str(&clean) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("could not rebuild a redacted value: {e}");
                value
            }
        }
    }

    #[must_use]
    pub fn apply(&self, text: &str) -> String {
        let mut out = rp_policy::redact(text);
        for s in &self.secrets {
            // Secrets appear JSON-escaped in serialized events.
            for form in [
                s.clone(),
                serde_json::to_string(s)
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_owned(),
            ] {
                if !form.is_empty() {
                    out = out.replace(&form, "[REDACTED]");
                }
            }
        }
        out
    }
}

/// Writes the trace folder of one run.
pub struct TraceWriter {
    dir: PathBuf,
    events: Mutex<std::fs::File>,
    redactor: Mutex<Redactor>,
}

impl TraceWriter {
    pub fn create(root: &Path, task_id: TaskId) -> std::io::Result<Self> {
        let dir = root.join(task_id.to_string());
        std::fs::create_dir_all(dir.join("screenshots"))?;
        let events = std::fs::File::create(dir.join("events.jsonl"))?;
        Ok(Self {
            dir,
            events: Mutex::new(events),
            redactor: Mutex::new(Redactor::default()),
        })
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// From now on, `value` is masked in everything written.
    pub fn add_secret(&self, value: &str) {
        if let Ok(mut r) = self.redactor.lock() {
            r.add_secret(value);
        }
    }

    fn redact(&self, text: &str) -> String {
        self.redactor
            .lock()
            .map(|r| r.apply(text))
            .unwrap_or_else(|_| rp_policy::redact(text))
    }

    /// Saves a screenshot and returns its path relative to the trace folder.
    pub fn save_screenshot(&self, step: u32, jpeg: &[u8]) -> Option<String> {
        let rel = format!("screenshots/step_{step:03}.jpg");
        match std::fs::write(self.dir.join(&rel), jpeg) {
            Ok(()) => Some(rel),
            Err(e) => {
                tracing::warn!("could not save {rel}: {e}");
                None
            }
        }
    }

    /// Writes the conversation without image data, redacted.
    pub fn write_transcript(&self, transcript: &Value) {
        let mut t = transcript.clone();
        strip_images(&mut t);
        let text = serde_json::to_string_pretty(&t).unwrap_or_default();
        if let Err(e) = std::fs::write(self.dir.join("transcript.json"), self.redact(&text)) {
            tracing::warn!("could not write the transcript: {e}");
        }
    }
}

impl EventSink for TraceWriter {
    fn emit(&self, event: &EventEnvelope) {
        let Ok(line) = serde_json::to_string(event) else {
            return;
        };
        let line = self.redact(&line);
        if let Ok(mut f) = self.events.lock()
            && let Err(e) = writeln!(f, "{line}")
        {
            tracing::warn!("could not write an event: {e}");
        }
    }
}

/// Replaces base64 image data with a note (the screenshots folder has the pictures).
fn strip_images(v: &mut Value) {
    match v {
        Value::Object(map) => {
            let is_image =
                map.contains_key("media_type") && map.get("data").is_some_and(Value::is_string);
            if is_image {
                map.insert("data".into(), Value::String("[image data omitted]".into()));
            }
            for (_, child) in map.iter_mut() {
                strip_images(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_images),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn secrets_and_images_are_removed() {
        let mut r = Redactor::default();
        r.add_secret("hunter2!");
        r.add_secret("a");
        assert_eq!(
            r.apply("typed hunter2! into a field"),
            "typed [REDACTED] into a field"
        );
        assert!(
            r.apply("key sk-ant-api03-abcdefghijklmnop")
                .contains("[REDACTED]")
        );

        let mut t = json!({ "content": [{ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": "AAAA" } }] });
        strip_images(&mut t);
        assert_eq!(t["content"][0]["source"]["data"], "[image data omitted]");
    }
}
