//! The in-process priority queue.

use std::collections::BTreeMap;

use super::{Priority, Queued, TaskQueue};

/// Waiting tasks ordered by (priority descending, arrival ascending).
///
/// Popping skips the tasks of users who are at their quota, so one user's backlog does not
/// hold up the others.
pub struct MemoryQueue<T> {
    items: BTreeMap<(std::cmp::Reverse<Priority>, u64), T>,
    next: u64,
}

impl<T> Default for MemoryQueue<T> {
    fn default() -> Self {
        Self {
            items: BTreeMap::new(),
            next: 0,
        }
    }
}

impl<T: Queued + Send> TaskQueue<T> for MemoryQueue<T> {
    fn push(&mut self, item: T) {
        self.next += 1;
        self.items
            .insert((std::cmp::Reverse(item.priority()), self.next), item);
    }

    fn pop_eligible(&mut self, may_start: &dyn Fn(&str) -> bool) -> Option<T> {
        let key = *self
            .items
            .iter()
            .find(|(_, t)| may_start(t.user()))
            .map(|(k, _)| k)?;
        self.items.remove(&key)
    }

    fn remove(&mut self, matches: &dyn Fn(&T) -> bool) -> Option<T> {
        let key = *self
            .items
            .iter()
            .find(|(_, t)| matches(t))
            .map(|(k, _)| k)?;
        self.items.remove(&key)
    }

    fn len(&self) -> usize {
        self.items.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Job(&'static str, Priority, &'static str);

    impl Queued for Job {
        fn priority(&self) -> Priority {
            self.1
        }
        fn user(&self) -> &str {
            self.2
        }
    }

    #[test]
    fn priority_first_then_arrival() {
        let mut q = MemoryQueue::default();
        q.push(Job("a", 0, "u"));
        q.push(Job("b", 5, "u"));
        q.push(Job("c", 0, "u"));
        q.push(Job("d", 5, "u"));
        let order: Vec<_> = std::iter::from_fn(|| q.pop_eligible(&|_| true))
            .map(|j| j.0)
            .collect();
        assert_eq!(order, ["b", "d", "a", "c"]);
    }

    #[test]
    fn users_at_their_quota_are_skipped() {
        let mut q = MemoryQueue::default();
        q.push(Job("a1", 9, "an"));
        q.push(Job("a2", 9, "an"));
        q.push(Job("b1", 0, "binh"));
        assert_eq!(q.pop_eligible(&|u| u != "an").unwrap().0, "b1");
        assert!(q.pop_eligible(&|u| u != "an").is_none());
        assert_eq!(q.remove(&|j| j.0 == "a2").unwrap().0, "a2");
        assert_eq!(q.len(), 1);
    }
}
