//! WebSocket messages on `/ws`. Text frames carry JSON [`ClientMsg`] / [`ServerMsg`]; binary
//! frames carry live-view pictures (see [`encode_frame`]).

use rp_core::{EventEnvelope, TaskId, UserInput};
use serde::{Deserialize, Serialize};

use crate::api::{FindingView, PendingApproval, TaskSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Pause,
    Resume,
    Cancel,
}

/// From the browser to the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Sends the task's events after `after_seq`, then its new events and live view.
    Subscribe {
        task_id: TaskId,
        after_seq: u64,
    },
    Unsubscribe {
        task_id: TaskId,
    },
    /// Task list updates (state, steps, cost) for every task.
    WatchTasks,
    Control {
        task_id: TaskId,
        action: ControlAction,
    },
    Approve {
        task_id: TaskId,
        approval_id: String,
        approve: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Takes the browser over from the agent (`active: true`) or hands it back. Operators only.
    Takeover {
        task_id: TaskId,
        active: bool,
    },
    /// Mouse and keyboard input for a task this client has taken over.
    Input {
        task_id: TaskId,
        input: UserInput,
    },
}

/// Where the agent is acting, in CSS pixels of the page's viewport.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Highlight {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub viewport_width: f64,
    pub viewport_height: f64,
}

/// From the server to the browser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Event {
        event: EventEnvelope,
    },
    /// Every stored event up to `last_seq` has been sent; live events follow.
    Replayed {
        task_id: TaskId,
        last_seq: u64,
    },
    Task {
        task: TaskSummary,
    },
    Approval {
        task_id: TaskId,
        approval: PendingApproval,
    },
    ApprovalClosed {
        task_id: TaskId,
        approval_id: String,
    },
    Highlight {
        task_id: TaskId,
        highlight: Option<Highlight>,
    },
    /// Someone took the browser over (`by` is their name) or handed it back.
    Takeover {
        task_id: TaskId,
        active: bool,
        by: Option<String>,
    },
    /// A researcher of a research task recorded a finding.
    Finding {
        task_id: TaskId,
        finding: FindingView,
    },
    /// The client fell behind and missed events: subscribe again from its last `seq`.
    Lagged {
        task_id: TaskId,
    },
    Error {
        message: String,
    },
}

/// A live-view picture: the 16 bytes of the task id, then the JPEG.
#[must_use]
pub fn encode_frame(task_id: TaskId, jpeg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + jpeg.len());
    out.extend_from_slice(task_id.as_bytes());
    out.extend_from_slice(jpeg);
    out
}

/// The task id and the JPEG of a binary frame.
#[must_use]
pub fn decode_frame(frame: &[u8]) -> Option<(TaskId, &[u8])> {
    let (id, jpeg) = frame.split_at_checked(16)?;
    let id: [u8; 16] = id.try_into().ok()?;
    Some((TaskId::from_bytes(id), jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let id = TaskId::new();
        let f = encode_frame(id, &[0xFF, 0xD8]);
        assert_eq!(decode_frame(&f), Some((id, &[0xFF, 0xD8][..])));
        assert_eq!(decode_frame(&[1, 2, 3]), None);
    }

    #[test]
    fn messages_have_a_type_tag() {
        let id = TaskId::new();
        let m = ClientMsg::Subscribe {
            task_id: id,
            after_seq: 4,
        };
        let json = serde_json::to_value(&m).unwrap();
        assert_eq!(json["type"], "subscribe");
        assert_eq!(serde_json::from_value::<ClientMsg>(json).unwrap(), m);
    }
}
