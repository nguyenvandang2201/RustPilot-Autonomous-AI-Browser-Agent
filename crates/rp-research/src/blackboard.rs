//! The findings of a whole research task, shared by its agents.

use std::sync::{Arc, Mutex};

use crate::finding::Finding;

/// Called with each finding added and its number (to stream them to the UI).
pub type OnFinding = Arc<dyn Fn(usize, &Finding) + Send + Sync>;

/// The most findings one research task keeps, so a looping agent cannot grow it forever.
pub const MAX_FINDINGS: usize = 2000;

/// Findings that every agent of one research task adds to and reads.
#[derive(Clone, Default)]
pub struct Blackboard {
    findings: Arc<Mutex<Vec<Finding>>>,
    on_add: Option<OnFinding>,
}

impl std::fmt::Debug for Blackboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Blackboard")
            .field("len", &self.len())
            .finish()
    }
}

/// Why a finding was not added.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddError {
    #[error("this quote from this page is already recorded")]
    Duplicate,
    #[error("the task already has {MAX_FINDINGS} findings")]
    Full,
}

impl Blackboard {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn on_add(mut self, f: OnFinding) -> Self {
        self.on_add = Some(f);
        self
    }

    /// Adds a finding; returns its number (from 1).
    pub fn add(&self, finding: Finding) -> Result<usize, AddError> {
        let n = {
            let mut list = self
                .findings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if list.len() >= MAX_FINDINGS {
                return Err(AddError::Full);
            }
            if list.iter().any(|f| {
                f.source_url == finding.source_url && f.evidence_quote == finding.evidence_quote
            }) {
                return Err(AddError::Duplicate);
            }
            list.push(finding.clone());
            list.len()
        };
        if let Some(f) = &self.on_add {
            f(n, &finding);
        }
        Ok(n)
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<Finding> {
        self.findings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The findings of one agent.
    #[must_use]
    pub fn by_agent(&self, agent: &str) -> Vec<Finding> {
        self.snapshot()
            .into_iter()
            .filter(|f| f.agent.as_deref() == Some(agent))
            .collect()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.findings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn f(url: &str, quote: &str) -> Finding {
        Finding {
            claim: "c".into(),
            evidence_quote: quote.into(),
            source_url: url.into(),
            source_title: String::new(),
            retrieved_at: 0,
            confidence: 0.5,
            subquestion: None,
            agent: Some("r1".into()),
        }
    }

    #[test]
    fn shared_between_clones_and_rejects_repeats() {
        let seen = Arc::new(AtomicUsize::new(0));
        let s2 = seen.clone();
        let board = Blackboard::new().on_add(Arc::new(move |_, _| {
            s2.fetch_add(1, Ordering::SeqCst);
        }));
        let other = board.clone();
        assert_eq!(board.add(f("https://a.test/", "q one")), Ok(1));
        assert_eq!(
            other.add(f("https://a.test/", "q one")),
            Err(AddError::Duplicate)
        );
        assert_eq!(other.add(f("https://b.test/", "q one")), Ok(2));
        assert_eq!(board.len(), 2);
        assert_eq!(board.by_agent("r1").len(), 2);
        assert_eq!(seen.load(Ordering::SeqCst), 2);
    }
}
