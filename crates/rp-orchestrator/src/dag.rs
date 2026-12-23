//! The tree of tasks and sub-tasks, for cascading cancels, leak checks and the UI.

use std::collections::{BTreeMap, HashMap};

use rp_core::TaskId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl NodeState {
    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone)]
pub struct TreeNode {
    pub id: TaskId,
    pub parent: Option<TaskId>,
    pub depth: u32,
    pub label: String,
    pub state: NodeState,
    /// In creation order.
    pub children: Vec<TaskId>,
}

/// Finished trees are dropped once their root ends, so the map only holds live work.
#[derive(Debug, Default)]
pub struct TaskTree {
    nodes: HashMap<TaskId, TreeNode>,
}

impl TaskTree {
    /// Adds a task. Fails when the parent is unknown or already finished.
    pub fn add(&mut self, id: TaskId, parent: Option<TaskId>, label: &str) -> Result<u32, String> {
        let depth = match parent {
            None => 0,
            Some(p) => {
                let node = self
                    .nodes
                    .get_mut(&p)
                    .ok_or_else(|| format!("no task {p}"))?;
                if node.state.is_finished() {
                    return Err(format!("task {p} has already finished"));
                }
                node.children.push(id);
                node.depth + 1
            }
        };
        self.nodes.insert(
            id,
            TreeNode {
                id,
                parent,
                depth,
                label: label.to_owned(),
                state: NodeState::Queued,
                children: Vec::new(),
            },
        );
        Ok(depth)
    }

    pub fn set_state(&mut self, id: TaskId, state: NodeState) {
        if let Some(n) = self.nodes.get_mut(&id) {
            n.state = state;
        }
        // A root whose whole tree has finished is forgotten.
        let root = self.root_of(id);
        if self.descendants_and_self(root).iter().all(|n| {
            self.nodes
                .get(n)
                .is_none_or(|node| node.state.is_finished())
        }) {
            for n in self.descendants_and_self(root) {
                self.nodes.remove(&n);
            }
        }
    }

    #[must_use]
    pub fn get(&self, id: TaskId) -> Option<&TreeNode> {
        self.nodes.get(&id)
    }

    #[must_use]
    pub fn root_of(&self, mut id: TaskId) -> TaskId {
        while let Some(p) = self.nodes.get(&id).and_then(|n| n.parent) {
            id = p;
        }
        id
    }

    /// The task and everything under it, parents before children.
    #[must_use]
    pub fn descendants_and_self(&self, id: TaskId) -> Vec<TaskId> {
        let mut out = vec![id];
        let mut i = 0;
        while i < out.len() {
            if let Some(n) = self.nodes.get(&out[i]) {
                out.extend(n.children.iter().copied());
            }
            i += 1;
        }
        out
    }

    /// Tasks in each state.
    #[must_use]
    pub fn counts(&self) -> BTreeMap<&'static str, usize> {
        let mut c = BTreeMap::new();
        for n in self.nodes.values() {
            let k = match n.state {
                NodeState::Queued => "queued",
                NodeState::Running => "running",
                NodeState::Done => "done",
                NodeState::Failed => "failed",
                NodeState::Cancelled => "cancelled",
            };
            *c.entry(k).or_insert(0) += 1;
        }
        c
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trees_are_walked_and_forgotten_when_done() {
        let mut t = TaskTree::default();
        let (r, a, b, c) = (TaskId::new(), TaskId::new(), TaskId::new(), TaskId::new());
        t.add(r, None, "lead").unwrap();
        assert_eq!(t.add(a, Some(r), "a").unwrap(), 1);
        t.add(b, Some(r), "b").unwrap();
        assert_eq!(t.add(c, Some(a), "c").unwrap(), 2);
        assert_eq!(t.descendants_and_self(r), vec![r, a, b, c]);
        assert_eq!(t.root_of(c), r);
        for id in [c, a, b] {
            t.set_state(id, NodeState::Done);
        }
        assert_eq!(t.len(), 4, "the root still runs");
        assert!(t.add(TaskId::new(), Some(a), "late").is_err());
        t.set_state(r, NodeState::Done);
        assert!(t.is_empty());
    }
}
