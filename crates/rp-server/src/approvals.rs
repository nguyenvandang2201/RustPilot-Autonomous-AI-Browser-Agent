//! Approvals asked from the web UI: the agent waits until a user decides, the task is
//! cancelled, or the wait times out (which counts as a refusal). Every request and every
//! decision goes to the audit log.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rp_agent::{ControlState, TaskControl};
use rp_core::{ApprovalAnswer, ApprovalRequest, Approver, TaskId};
use rp_protocol::{PendingApproval, ServerMsg, TaskState};
use rp_store::Store;
use tokio::sync::oneshot;

use crate::hub::Hub;
use crate::runner::now_ms;

/// The longest note a user can attach to a decision.
pub(crate) const MAX_NOTE_CHARS: usize = 1000;
/// The longest value a user can put in place of the agent's.
pub(crate) const MAX_VALUE_CHARS: usize = 10_000;

/// A user's answer and who gave it.
#[derive(Debug, Clone)]
pub(crate) struct Decision {
    pub answer: ApprovalAnswer,
    pub actor: String,
}

struct Pending {
    view: PendingApproval,
    /// The artifact with the page and the element outlined.
    screenshot: Option<String>,
    answer: oneshot::Sender<Decision>,
}

/// Why a decision was not taken.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    NoSuchApproval,
    Invalid(String),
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

    /// Every approval waiting, oldest first.
    pub fn inbox(&self) -> Vec<(TaskId, PendingApproval)> {
        let mut all: Vec<_> = self
            .pending()
            .iter()
            .flat_map(|(t, l)| l.iter().map(|p| (*t, p.view.clone())))
            .collect();
        all.sort_by_key(|(_, v)| v.created_ms);
        all
    }

    /// The artifact id of an approval's picture.
    pub fn screenshot(&self, task: TaskId, id: &str) -> Option<String> {
        self.pending()
            .get(&task)?
            .iter()
            .find(|p| p.view.id == id)?
            .screenshot
            .clone()
    }

    /// Answers a pending approval.
    pub fn decide(&self, task: TaskId, id: &str, mut d: Decision) -> Result<(), Refused> {
        if let Some(n) = &d.answer.note {
            if n.chars().count() > MAX_NOTE_CHARS {
                return Err(Refused::Invalid(format!(
                    "the note is longer than {MAX_NOTE_CHARS} characters"
                )));
            }
            if n.trim().is_empty() {
                d.answer.note = None;
            }
        }
        let mut map = self.pending();
        let list = map.get_mut(&task).ok_or(Refused::NoSuchApproval)?;
        let i = list
            .iter()
            .position(|p| p.view.id == id)
            .ok_or(Refused::NoSuchApproval)?;
        if let Some(v) = &d.answer.value {
            if list[i].view.value.is_none() {
                return Err(Refused::Invalid(
                    "this action enters no value, so there is none to change".into(),
                ));
            }
            if v.chars().count() > MAX_VALUE_CHARS {
                return Err(Refused::Invalid(format!(
                    "the value is longer than {MAX_VALUE_CHARS} characters"
                )));
            }
            if !d.answer.approved {
                d.answer.value = None;
            }
        }
        let p = list.remove(i);
        p.answer.send(d).map_err(|_| Refused::NoSuchApproval)
    }

    fn add(
        &self,
        task: TaskId,
        view: PendingApproval,
        screenshot: Option<String>,
    ) -> oneshot::Receiver<Decision> {
        let (tx, rx) = oneshot::channel();
        self.pending().entry(task).or_default().push(Pending {
            view,
            screenshot,
            answer: tx,
        });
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
    pub store: Store,
    pub control: Arc<TaskControl>,
    pub timeout: Duration,
}

impl UiApprover {
    async fn set_state(&self, state: TaskState) {
        if let Err(e) = self.store.set_live_state(self.task, state).await {
            tracing::warn!(task = %self.task, "task state: {e}");
            return;
        }
        if let Ok(Some((task, _, _))) = self.store.task(self.task).await {
            self.hub.announce(&ServerMsg::Task { task });
        }
    }

    async fn audit(&self, actor: &str, action: &str, detail: &str) {
        let task = self.task.to_string();
        if let Err(e) = self
            .store
            .audit(now_ms(), actor, action, Some(&task), detail)
            .await
        {
            tracing::error!("audit log: {e}");
        }
    }
}

#[async_trait]
impl Approver for UiApprover {
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalAnswer {
        let n = self
            .approvals
            .next
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let created_ms = now_ms();
        let timeout_ms = u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX);
        let view = PendingApproval {
            id: format!("a{}", n + 1),
            summary: request.summary.clone(),
            reason: request.reason.clone(),
            risk: request.risk,
            page_url: request.page_url.clone(),
            value: request.value.clone(),
            screenshot: request.screenshot.is_some(),
            created_ms,
            expires_ms: created_ms.saturating_add(timeout_ms),
        };
        // The picture is stored first so the UI can load it as soon as it hears of the
        // approval.
        let screenshot = match &request.screenshot {
            Some(jpeg) => match self
                .store
                .put_artifact(Some(self.task), "approval", "image/jpeg", jpeg)
                .await
            {
                Ok(id) => Some(id),
                Err(e) => {
                    tracing::warn!(task = %self.task, "approval picture: {e}");
                    None
                }
            },
            None => None,
        };
        let view = PendingApproval {
            screenshot: screenshot.is_some(),
            ..view
        };
        let id = view.id.clone();
        // The state first: whoever sees the approval also sees the task waiting for it.
        self.set_state(TaskState::AwaitingApproval).await;
        let rx = self.approvals.add(self.task, view.clone(), screenshot);
        let notice = ServerMsg::Approval {
            task_id: self.task,
            approval: view,
        };
        let channel = self.hub.channel(self.task);
        if let Some(ch) = &channel {
            ch.notice(&notice);
        }
        // For the approvals inbox, which watches every task.
        self.hub.announce(&notice);
        self.audit(
            "agent",
            "approval.requested",
            &format!(
                "{id}: {} ({:?} risk) on {}: {}",
                request.summary, request.risk, request.page_url, request.reason
            ),
        )
        .await;

        let (answer, actor, action) = tokio::select! {
            d = rx => match d {
                Ok(d) => {
                    let action = if d.answer.approved { "approval.approved" } else { "approval.rejected" };
                    (d.answer, d.actor, action)
                }
                Err(_) => (ApprovalAnswer::no(), "system".to_owned(), "approval.dropped"),
            },
            () = tokio::time::sleep(self.timeout) => {
                tracing::info!(task = %self.task, "approval {id} timed out; refused");
                (ApprovalAnswer::no(), "system".to_owned(), "approval.timed_out")
            }
            () = self.control.cancelled() => {
                (ApprovalAnswer::no(), "system".to_owned(), "approval.cancelled")
            }
        };
        self.approvals.remove(self.task, &id);
        let notice = ServerMsg::ApprovalClosed {
            task_id: self.task,
            approval_id: id.clone(),
        };
        if let Some(ch) = &channel {
            ch.notice(&notice);
        }
        self.hub.announce(&notice);
        let next = if self.control.state() == ControlState::Pause {
            TaskState::Paused
        } else {
            TaskState::Running
        };
        self.set_state(next).await;
        let mut detail = id;
        if answer.value.is_some() {
            // The value itself may be private: only the fact that it changed is kept.
            detail.push_str(", value changed");
        }
        if let Some(n) = &answer.note {
            detail.push_str(&format!(", note: {n}"));
        }
        self.audit(&actor, action, &detail).await;
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, value: Option<&str>) -> PendingApproval {
        PendingApproval {
            id: id.into(),
            summary: "type".into(),
            reason: "r".into(),
            risk: rp_core::RiskLevel::High,
            page_url: "https://a.test/".into(),
            value: value.map(str::to_owned),
            screenshot: false,
            created_ms: 1,
            expires_ms: 2,
        }
    }

    fn decision(approved: bool, value: Option<&str>, note: Option<&str>) -> Decision {
        Decision {
            answer: ApprovalAnswer {
                approved,
                value: value.map(str::to_owned),
                note: note.map(str::to_owned),
            },
            actor: "an".into(),
        }
    }

    #[test]
    fn decisions_are_checked() {
        let a = Approvals::default();
        let t = TaskId::new();
        let mut plain = a.add(t, view("a1", None), None);
        let mut typed = a.add(t, view("a2", Some("hello")), Some("art".into()));
        assert_eq!(a.inbox().len(), 2);
        assert_eq!(a.screenshot(t, "a2").as_deref(), Some("art"));

        assert!(matches!(
            a.decide(t, "a1", decision(true, Some("x"), None)),
            Err(Refused::Invalid(_))
        ));
        let long = "n".repeat(MAX_NOTE_CHARS + 1);
        assert!(matches!(
            a.decide(t, "a1", decision(false, None, Some(&long))),
            Err(Refused::Invalid(_))
        ));
        assert_eq!(
            a.decide(t, "zz", decision(true, None, None)),
            Err(Refused::NoSuchApproval)
        );
        a.decide(t, "a1", decision(false, None, Some("  ")))
            .unwrap();
        let d = plain.try_recv().unwrap();
        assert!(!d.answer.approved && d.answer.note.is_none());

        a.decide(t, "a2", decision(true, Some("bye"), Some("shorter")))
            .unwrap();
        let d = typed.try_recv().unwrap();
        assert_eq!(d.answer.value.as_deref(), Some("bye"));
        assert_eq!(d.answer.note.as_deref(), Some("shorter"));
        assert!(a.inbox().is_empty());
    }
}
