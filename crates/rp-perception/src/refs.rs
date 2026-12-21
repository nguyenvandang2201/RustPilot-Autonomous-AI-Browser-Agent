//! Stable element references (`ref_N`) for one tab.

use std::collections::HashMap;

/// Maps `ref_N` to DOM backend node ids for one tab.
///
/// A node keeps its reference for as long as the tab stays on the same document: numbers are
/// never reused or renumbered until [`reset`](Self::reset) is called on navigation.
#[derive(Debug, Clone, Default)]
pub struct RefRegistry {
    next: u32,
    by_node: HashMap<i64, u32>,
    by_ref: HashMap<u32, i64>,
}

impl RefRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The reference of `backend_node_id`, assigning the next number on first sight.
    pub fn ref_for(&mut self, backend_node_id: i64) -> String {
        let n = *self.by_node.entry(backend_node_id).or_insert_with(|| {
            self.next += 1;
            self.next
        });
        self.by_ref.insert(n, backend_node_id);
        format!("ref_{n}")
    }

    /// The node a reference points to, if it was handed out on this document.
    #[must_use]
    pub fn resolve(&self, reference: &str) -> Option<i64> {
        let n: u32 = reference.trim().strip_prefix("ref_")?.parse().ok()?;
        self.by_ref.get(&n).copied()
    }

    /// Forgets every reference (the tab navigated to a new document).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.by_ref.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_ref.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_stable_until_reset() {
        let mut r = RefRegistry::new();
        assert_eq!(r.ref_for(40), "ref_1");
        assert_eq!(r.ref_for(7), "ref_2");
        assert_eq!(r.ref_for(40), "ref_1");
        assert_eq!(r.resolve("ref_2"), Some(7));
        assert_eq!(r.resolve("ref_9"), None);
        assert_eq!(r.resolve("button"), None);
        r.reset();
        assert_eq!(r.resolve("ref_1"), None);
        assert_eq!(r.ref_for(7), "ref_1");
    }
}
