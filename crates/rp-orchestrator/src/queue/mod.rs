//! Queues of tasks waiting for a slot.

pub mod memory;

pub use memory::MemoryQueue;

/// Higher runs first; equal priorities run in the order they were queued.
pub type Priority = i32;

/// What a queue needs to know about a waiting task.
pub trait Queued {
    fn priority(&self) -> Priority;
    /// Whose quota the task counts against.
    fn user(&self) -> &str;
}

/// A queue of waiting tasks in one process ([`MemoryQueue`]). Cluster mode queues tasks on
/// NATS JetStream instead, with its own interface ([`crate::dist`]).
pub trait TaskQueue<T: Queued>: Send {
    fn push(&mut self, item: T);
    /// The next task whose user `may_start`, by priority then age.
    fn pop_eligible(&mut self, may_start: &dyn Fn(&str) -> bool) -> Option<T>;
    /// Takes a waiting task out (it was cancelled).
    fn remove(&mut self, matches: &dyn Fn(&T) -> bool) -> Option<T>;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
