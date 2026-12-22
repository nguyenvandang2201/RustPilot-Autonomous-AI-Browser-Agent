//! Approvals asked from the web UI: the agent waits until the user decides, the task is
//! cancelled, or the wait times out (which counts as a refusal).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rp_agent::TaskControl;
use rp_core::{ApprovalRequest, Approver, TaskId};
use rp_protocol::{PendingApproval, ServerMsg};
use tokio::sync::oneshot;

use crate::hub::Hub;

struct Pending {
    view: PendingApproval,
    answer: oneshot::Sender<bool>,
}

#[derive(Default)]
pub(crate) struct Approvals {
    pending: Mutex<HashMap<TaskId, Vec<Pending>>>,
    next: std::sync::atomic::AtomicU64,
}

impl Approvals {
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<TaskId, Vec<Pending>>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn list(&self, task: TaskId) -> Vec<PendingApproval> {
        self.pending()
            .get(&task)
            .map(|l| l.iter().map(|p| p.view.clone()).collect())
            .unwrap_or_default()
    }

    /// Answers a pending approval; false when there is no such approval.
    pub fn decide(&self, task: TaskId, id: &str, approve: bool) -> bool {
        let mut map = self.pending();
        let Some(list) = map.get_mut(&task) else {
            return false;
        };
        let Some(i) = list.iter().position(|p| p.view.id == id) else {
            return false;
        };
        let p = list.remove(i);
        p.answer.send(approve).is_ok()
    }

    fn add(&self, task: TaskId, view: PendingApproval) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.pending()
            .entry(task)
            .or_default()
            .push(Pending { view, answer: tx });
        rx
    }

    fn remove(&self, task: TaskId, id: &str) {
        if let Some(list) = self.pending().get_mut(&task) {
            list.retain(|p| p.view.id != id);
        }
    }

    /// Drops every approval of a task (each counts as refused).
    pub fn clear(&self, task: TaskId) {
        self.pending().remove(&task);
    }
}

/// The approver of one task run from the server.
pub(crate) struct UiApprover {
    pub task: TaskId,
    pub approvals: Arc<Approvals>,
    pub hub: Arc<Hub>,
    pub control: Arc<TaskControl>,
    pub timeout: Duration,
}

#[async_trait]
impl Approver for UiApprover {
    async fn approve(&self, request: &ApprovalRequest) -> bool {
        let n = self
            .approvals
            .next
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let view = PendingApproval {
            id: format!("a{}", n + 1),
            summary: request.summary.clone(),
            reason: request.reason.clone(),
            risk: request.risk,
            page_url: request.page_url.clone(),
        };
        let id = view.id.clone();
        let rx = self.approvals.add(self.task, view.clone());
        let channel = self.hub.channel(self.task);
        if let Some(ch) = &channel {
            ch.notice(&ServerMsg::Approval {
                task_id: self.task,
                approval: view,
            });
        }
        let approved = tokio::select! {
            answer = rx => answer.unwrap_or(false),
            () = tokio::time::sleep(self.timeout) => {
                tracing::info!(task = %self.task, "approval {id} timed out; refused");
                false
            }
            () = self.control.cancelled() => false,
        };
        self.approvals.remove(self.task, &id);
        if let Some(ch) = &channel {
            ch.notice(&ServerMsg::ApprovalClosed {
                task_id: self.task,
                approval_id: id,
            });
        }
        approved
    }
}
