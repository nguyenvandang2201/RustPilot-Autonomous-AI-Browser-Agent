//! Pause, resume, take over and cancel a running task from outside the agent loop.

use std::sync::Arc;

use tokio::sync::watch;

/// What the user wants the task to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlState {
    Run,
    Pause,
    /// The user drives the browser; the agent waits and reads the page again afterwards.
    Takeover,
    Cancel,
}

/// A handle shared between the agent loop and whoever controls the task.
///
/// The loop looks at it before every step, so a pause or a cancel takes effect within one
/// step; a cancel also interrupts a model call in progress.
#[derive(Debug)]
pub struct TaskControl {
    state: watch::Sender<ControlState>,
}

impl Default for TaskControl {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskControl {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: watch::Sender::new(ControlState::Run),
        }
    }

    #[must_use]
    pub fn state(&self) -> ControlState {
        *self.state.borrow()
    }

    /// Asks the task to wait before its next step. Returns false once it is cancelled.
    pub fn pause(&self) -> bool {
        self.state.send_if_modified(|s| {
            if *s == ControlState::Run {
                *s = ControlState::Pause;
                true
            } else {
                false
            }
        });
        self.state() != ControlState::Cancel
    }

    /// Lets a paused task go on. Returns false once it is cancelled.
    pub fn resume(&self) -> bool {
        self.state.send_if_modified(|s| {
            if *s == ControlState::Pause {
                *s = ControlState::Run;
                true
            } else {
                false
            }
        });
        self.state() != ControlState::Cancel
    }

    /// Hands the browser to the user: the agent stops before its next browser call.
    /// Returns false when the task is cancelled or already taken over.
    pub fn take_over(&self) -> bool {
        self.state.send_if_modified(|s| {
            if matches!(s, ControlState::Run | ControlState::Pause) {
                *s = ControlState::Takeover;
                true
            } else {
                false
            }
        })
    }

    /// Gives the browser back to the agent. Returns false unless it was taken over.
    pub fn hand_back(&self) -> bool {
        self.state.send_if_modified(|s| {
            if *s == ControlState::Takeover {
                *s = ControlState::Run;
                true
            } else {
                false
            }
        })
    }

    /// Stops the task for good.
    pub fn cancel(&self) {
        self.state.send_replace(ControlState::Cancel);
    }

    /// A control for a sub-task: cancelling this task cancels the sub-task too (within one
    /// scheduler tick), while a pause or a takeover of this task does not carry over.
    #[must_use]
    pub fn child(self: &Arc<Self>) -> Arc<TaskControl> {
        let child = Arc::new(TaskControl::new());
        if self.state() == ControlState::Cancel {
            child.cancel();
            return child;
        }
        let parent = Arc::clone(self);
        let weak = Arc::downgrade(&child);
        let mut own = child.state.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                () = parent.cancelled() => {
                    if let Some(c) = weak.upgrade() {
                        c.cancel();
                    }
                }
                // The sub-task was cancelled or is gone.
                _ = own.wait_for(|s| *s == ControlState::Cancel) => {}
            }
        });
        child
    }

    /// Every change of the state from now on (to mirror it elsewhere).
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<ControlState> {
        self.state.subscribe()
    }

    /// Resolves once the task is cancelled.
    pub async fn cancelled(&self) {
        let mut rx = self.state.subscribe();
        let _ = rx.wait_for(|s| *s == ControlState::Cancel).await;
    }

    /// Waits while the task is in `state` and returns the state that ended the wait.
    pub(crate) async fn wait_while(&self, state: ControlState) -> ControlState {
        let mut rx = self.state.subscribe();
        match rx.wait_for(|s| *s != state).await {
            Ok(s) => *s,
            Err(_) => ControlState::Cancel,
        }
    }

    /// Waits while the task is paused and returns the state that ended the wait.
    pub(crate) async fn wait_while_paused(&self) -> ControlState {
        self.wait_while(ControlState::Pause).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn pause_waits_until_resume_or_cancel() {
        let c = Arc::new(TaskControl::new());
        assert!(c.pause());
        let waiter = tokio::spawn({
            let c = Arc::clone(&c);
            async move { c.wait_while_paused().await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        assert!(c.resume());
        assert_eq!(waiter.await.unwrap(), ControlState::Run);

        c.pause();
        c.cancel();
        assert_eq!(c.wait_while_paused().await, ControlState::Cancel);
        assert!(!c.resume(), "a cancelled task stays cancelled");
        assert!(!c.pause());
        c.cancelled().await;
    }

    #[tokio::test]
    async fn cancelling_a_task_cancels_its_children_and_grandchildren() {
        let root = Arc::new(TaskControl::new());
        let child = root.child();
        let grandchild = child.child();
        let other = root.child();
        root.pause();
        assert_eq!(
            child.state(),
            ControlState::Run,
            "a pause does not carry over"
        );
        other.cancel();
        assert_eq!(
            root.state(),
            ControlState::Pause,
            "a child does not cancel its parent"
        );
        root.cancel();
        tokio::time::timeout(Duration::from_secs(1), grandchild.cancelled())
            .await
            .unwrap();
        assert_eq!(child.state(), ControlState::Cancel);
        let late = root.child();
        assert_eq!(late.state(), ControlState::Cancel);
    }

    #[tokio::test]
    async fn takeover_holds_until_handed_back() {
        let c = Arc::new(TaskControl::new());
        assert!(!c.hand_back());
        assert!(c.take_over());
        assert!(!c.take_over());
        c.resume();
        assert_eq!(
            c.state(),
            ControlState::Takeover,
            "resume does not end a takeover"
        );
        let waiter = tokio::spawn({
            let c = Arc::clone(&c);
            async move { c.wait_while(ControlState::Takeover).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        assert!(c.hand_back());
        assert_eq!(waiter.await.unwrap(), ControlState::Run);
        assert!(c.pause());
        assert!(c.take_over(), "a paused task can be taken over");
        c.cancel();
        assert!(!c.take_over());
    }
}
