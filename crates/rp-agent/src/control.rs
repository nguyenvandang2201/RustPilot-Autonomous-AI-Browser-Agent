//! Pause, resume and cancel a running task from outside the agent loop.

use tokio::sync::watch;

/// What the user wants the task to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlState {
    Run,
    Pause,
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

    /// Stops the task for good.
    pub fn cancel(&self) {
        self.state.send_replace(ControlState::Cancel);
    }

    /// Resolves once the task is cancelled.
    pub async fn cancelled(&self) {
        let mut rx = self.state.subscribe();
        let _ = rx.wait_for(|s| *s == ControlState::Cancel).await;
    }

    /// Waits while the task is paused and returns the state that ended the wait.
    pub(crate) async fn wait_while_paused(&self) -> ControlState {
        let mut rx = self.state.subscribe();
        match rx.wait_for(|s| *s != ControlState::Pause).await {
            Ok(s) => *s,
            Err(_) => ControlState::Cancel,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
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
}
