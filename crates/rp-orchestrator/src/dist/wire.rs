//! What the coordinator and the workers send each other.

use base64::Engine as _;
use rp_core::{ApprovalAnswer, ApprovalRequest, EventEnvelope, TaskId, TaskSpec};
use serde::{Deserialize, Serialize};

/// A task for a worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub task_id: TaskId,
    pub spec: TaskSpec,
    pub submitted_ms: u64,
    /// The W3C `traceparent` of the request that queued it, when tracing is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
}

/// What a worker sends about a task, in order, on the task's subjects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMsg {
    /// Events of the run, in order.
    Events { events: Vec<EventEnvelope> },
    /// The screenshot of a step, sent before the events that name it. `name` is its file in
    /// the trace's `screenshots/` folder.
    Screenshot {
        step: u32,
        name: String,
        #[serde(with = "b64")]
        jpeg: Vec<u8>,
    },
    /// The worker gave the task up without finishing it (it failed on too many workers, or
    /// could not start): the coordinator ends it.
    Abandoned { detail: String },
}

/// A worker's heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerInfo {
    pub id: String,
    pub host: String,
    pub version: String,
    pub slots: usize,
    pub running: Vec<TaskId>,
    /// Takes no new tasks: it is stopping.
    pub draining: bool,
    pub started_ms: u64,
    pub seen_ms: u64,
}

/// An approval request with its picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAsk {
    pub request: ApprovalRequest,
    #[serde(with = "b64_opt", default)]
    pub screenshot: Option<Vec<u8>>,
}

impl ApprovalAsk {
    #[must_use]
    pub fn of(request: &ApprovalRequest) -> Self {
        let mut r = request.clone();
        let screenshot = r.screenshot.take();
        Self {
            request: r,
            screenshot,
        }
    }

    #[must_use]
    pub fn into_request(self) -> ApprovalRequest {
        ApprovalRequest {
            screenshot: self.screenshot,
            ..self.request
        }
    }
}

/// The coordinator's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalReply {
    pub answer: ApprovalAnswer,
}

mod b64 {
    use super::*;

    pub fn serialize<S: serde::Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(serde::de::Error::custom)
    }
}

mod b64_opt {
    use super::*;

    pub fn serialize<S: serde::Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(b) => s.serialize_some(&base64::engine::general_purpose::STANDARD.encode(b)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|t| {
                base64::engine::general_purpose::STANDARD
                    .decode(t)
                    .map_err(serde::de::Error::custom)
            })
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn messages_survive_json() {
        let shot = WorkerMsg::Screenshot {
            step: 3,
            name: "step_003.jpg".into(),
            jpeg: vec![0xFF, 0xD8, 0, 1, 0xFF, 0xD9],
        };
        let json = serde_json::to_string(&shot).unwrap();
        assert!(json.contains("\"type\":\"screenshot\""), "{json}");
        assert_eq!(serde_json::from_str::<WorkerMsg>(&json).unwrap(), shot);

        let request = ApprovalRequest {
            call_id: "c1".into(),
            action: "left_click".into(),
            screenshot: Some(vec![1, 2, 3]),
            ..ApprovalRequest::default()
        };
        let ask = ApprovalAsk::of(&request);
        let back: ApprovalAsk =
            serde_json::from_str(&serde_json::to_string(&ask).unwrap()).unwrap();
        assert_eq!(back.into_request(), request);
    }
}
