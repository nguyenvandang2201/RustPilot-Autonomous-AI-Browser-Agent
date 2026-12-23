//! Budgets for a tree of tasks.
//!
//! A sub-task gets a share of its parent's budget, and that share is reserved until the
//! sub-task ends: the children of a task can never spend more together than the task has
//! left. When a child ends, its reservation is released and what it really spent is charged
//! to it and to every ancestor, so the root's limit holds for the whole tree.

use std::sync::{Arc, Mutex};

/// The default limit on how deep sub-tasks nest (a lead, its sub-agents, theirs).
pub const DEFAULT_MAX_DEPTH: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum BudgetError {
    #[error("sub-tasks may nest at most {max} levels deep")]
    TooDeep { max: u32 },
    #[error("the task tree has no budget left (cost {cost_usd:.4} USD, {steps} steps)")]
    Exhausted { cost_usd: f64, steps: u32 },
}

/// What a task may spend.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Allowance {
    pub cost_usd: f64,
    pub steps: u32,
}

impl Allowance {
    #[must_use]
    pub fn min(self, other: Allowance) -> Allowance {
        Allowance {
            cost_usd: self.cost_usd.min(other.cost_usd),
            steps: self.steps.min(other.steps),
        }
    }
}

#[derive(Debug, Default)]
struct Account {
    spent_cost: f64,
    spent_steps: u32,
    reserved_cost: f64,
    reserved_steps: u32,
}

#[derive(Debug)]
struct Node {
    limit: Allowance,
    depth: u32,
    max_depth: u32,
    account: Mutex<Account>,
}

impl Account {
    fn left(&self, limit: Allowance) -> Allowance {
        Allowance {
            cost_usd: (limit.cost_usd - self.spent_cost - self.reserved_cost).max(0.0),
            steps: limit
                .steps
                .saturating_sub(self.spent_steps)
                .saturating_sub(self.reserved_steps),
        }
    }
}

impl Node {
    fn left(&self) -> Allowance {
        self.account.lock().map_or(
            Allowance {
                cost_usd: 0.0,
                steps: 0,
            },
            |a| a.left(self.limit),
        )
    }
}

/// A task's budget, a node of the tree.
#[derive(Debug, Clone)]
pub struct Budget {
    node: Arc<Node>,
}

/// A share reserved for a sub-task. Settle it with what the sub-task spent; dropping it
/// unsettled charges the whole share (the safe side).
#[derive(Debug)]
pub struct Reservation {
    parent: Arc<Node>,
    share: Allowance,
    settled: bool,
    /// The sub-task's own budget.
    pub budget: Budget,
}

impl Budget {
    /// The budget of a task without a parent.
    #[must_use]
    pub fn root(limit: Allowance) -> Self {
        Self::root_with_depth(limit, DEFAULT_MAX_DEPTH)
    }

    #[must_use]
    pub fn root_with_depth(limit: Allowance, max_depth: u32) -> Self {
        Self {
            node: Arc::new(Node {
                limit,
                depth: 0,
                max_depth,
                account: Mutex::new(Account::default()),
            }),
        }
    }

    /// 0 for a root task.
    #[must_use]
    pub fn depth(&self) -> u32 {
        self.node.depth
    }

    /// Whether this task may start sub-tasks.
    #[must_use]
    pub fn can_spawn(&self) -> bool {
        self.node.depth < self.node.max_depth
    }

    #[must_use]
    pub fn limit(&self) -> Allowance {
        self.node.limit
    }

    /// What is left after spending and reservations.
    #[must_use]
    pub fn left(&self) -> Allowance {
        self.node.left()
    }

    /// Reserves at most `wanted` for a sub-task.
    pub fn reserve(&self, wanted: Allowance) -> Result<Reservation, BudgetError> {
        if !self.can_spawn() {
            return Err(BudgetError::TooDeep {
                max: self.node.max_depth,
            });
        }
        let mut a = self
            .node
            .account
            .lock()
            .map_err(|_| BudgetError::Exhausted {
                cost_usd: 0.0,
                steps: 0,
            })?;
        let left = a.left(self.node.limit);
        let share = wanted.min(left);
        if share.cost_usd <= 0.0 || share.steps == 0 {
            return Err(BudgetError::Exhausted {
                cost_usd: left.cost_usd,
                steps: left.steps,
            });
        }
        a.reserved_cost += share.cost_usd;
        a.reserved_steps += share.steps;
        drop(a);
        Ok(Reservation {
            parent: Arc::clone(&self.node),
            share,
            settled: false,
            budget: Budget {
                node: Arc::new(Node {
                    limit: share,
                    depth: self.node.depth + 1,
                    max_depth: self.node.max_depth,
                    account: Mutex::new(Account::default()),
                }),
            },
        })
    }

    /// Splits what is left evenly among `n` sub-tasks, each capped at `cap`.
    #[must_use]
    pub fn share_of(&self, n: usize, cap: Allowance) -> Allowance {
        let n = n.max(1);
        let left = self.left();
        Allowance {
            cost_usd: left.cost_usd / n as f64,
            steps: left.steps / u32::try_from(n).unwrap_or(u32::MAX),
        }
        .min(cap)
    }

    /// Records spending by this task itself (not by its sub-tasks).
    pub fn charge(&self, cost_usd: f64, steps: u32) {
        if let Ok(mut a) = self.node.account.lock() {
            a.spent_cost += cost_usd;
            a.spent_steps = a.spent_steps.saturating_add(steps);
        }
    }

    /// Total spent by this task and its settled sub-tasks.
    #[must_use]
    pub fn spent(&self) -> Allowance {
        self.node.account.lock().map_or(
            Allowance {
                cost_usd: 0.0,
                steps: 0,
            },
            |a| Allowance {
                cost_usd: a.spent_cost,
                steps: a.spent_steps,
            },
        )
    }
}

impl Reservation {
    #[must_use]
    pub fn share(&self) -> Allowance {
        self.share
    }

    /// Releases the share and charges the parent with what the sub-task spent (its own
    /// spending plus that of its settled sub-tasks), capped at the share.
    pub fn settle(mut self) {
        self.finish(None);
    }

    fn finish(&mut self, spent: Option<Allowance>) {
        if self.settled {
            return;
        }
        self.settled = true;
        let spent = spent.unwrap_or_else(|| self.budget.spent()).min(self.share);
        if let Ok(mut a) = self.parent.account.lock() {
            a.reserved_cost = (a.reserved_cost - self.share.cost_usd).max(0.0);
            a.reserved_steps = a.reserved_steps.saturating_sub(self.share.steps);
            a.spent_cost += spent.cost_usd;
            a.spent_steps = a.spent_steps.saturating_add(spent.steps);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // A sub-task that was never settled (a panic, a lost handle) keeps its whole share
        // charged, so the tree cannot overspend through it.
        let share = self.share;
        self.finish(Some(share));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(cost_usd: f64, steps: u32) -> Allowance {
        Allowance { cost_usd, steps }
    }

    #[test]
    fn children_never_get_more_than_the_parent_has_left() {
        let root = Budget::root(a(1.0, 100));
        let r1 = root.reserve(a(0.6, 40)).unwrap();
        let r2 = root.reserve(a(0.6, 40)).unwrap();
        assert!(
            (r2.share().cost_usd - 0.4).abs() < 1e-9,
            "only what is left"
        );
        assert_eq!(r2.share().steps, 40);
        assert!(
            root.reserve(a(0.1, 1)).is_err(),
            "nothing left while both run"
        );
        r1.budget.charge(0.2, 10);
        r1.settle();
        let left = root.left();
        assert!(
            (left.cost_usd - 0.4).abs() < 1e-9,
            "0.6 released, 0.2 spent"
        );
        drop(r2);
        assert!((root.left().cost_usd - 0.4).abs() < 1e-9);
        assert!(
            (root.spent().cost_usd - 0.6).abs() < 1e-9,
            "an unsettled share counts as spent"
        );
    }

    #[test]
    fn spending_rolls_up_to_the_root() {
        let root = Budget::root(a(1.0, 100));
        let child = root.reserve(a(0.5, 50)).unwrap();
        let grandchild = child.budget.reserve(a(0.3, 30)).unwrap();
        grandchild.budget.charge(0.25, 12);
        child.budget.charge(0.1, 3);
        grandchild.settle();
        child.settle();
        let spent = root.spent();
        assert!((spent.cost_usd - 0.35).abs() < 1e-9);
        assert_eq!(spent.steps, 15);
    }

    #[test]
    fn nesting_is_limited() {
        let root = Budget::root(a(1.0, 100));
        let c = root.reserve(a(0.5, 50)).unwrap();
        let g = c.budget.reserve(a(0.2, 20)).unwrap();
        assert_eq!(g.budget.depth(), 2);
        assert!(!g.budget.can_spawn());
        assert_eq!(
            g.budget.reserve(a(0.1, 1)).unwrap_err(),
            BudgetError::TooDeep { max: 2 }
        );
    }

    #[test]
    fn shares_split_what_is_left() {
        let root = Budget::root(a(1.0, 100));
        let s = root.share_of(4, a(0.2, 40));
        assert!((s.cost_usd - 0.2).abs() < 1e-9);
        assert_eq!(s.steps, 25);
    }
}
