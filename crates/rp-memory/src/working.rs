//! Working memory: findings the agent saves during one task.
//!
//! Tool results are cleared from the context as a task grows (context editing), so facts the
//! agent needs later are saved with `save_finding`. They are kept here, shown to the judge, and
//! listed again after a compaction.

use serde::{Deserialize, Serialize};

/// The most findings kept; the oldest go first.
const MAX_FINDINGS: usize = 50;
/// The longest finding kept, in characters.
const MAX_CHARS: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// A short name; saving the same key again replaces the value.
    pub key: String,
    pub value: String,
    /// The page the finding came from.
    pub source: String,
    pub step: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingMemory {
    findings: Vec<Finding>,
}

fn cap(text: &str, max: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max {
        t.to_owned()
    } else {
        let mut s: String = t.chars().take(max).collect();
        s.push('…');
        s
    }
}

impl WorkingMemory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Saves a finding; the same key replaces the earlier value.
    pub fn save(&mut self, key: &str, value: &str, source: &str, step: u32) {
        let key = cap(key, 80);
        let finding = Finding {
            key: key.clone(),
            value: cap(value, MAX_CHARS),
            source: cap(source, 300),
            step,
        };
        if let Some(old) = self.findings.iter_mut().find(|f| f.key == key) {
            *old = finding;
            return;
        }
        self.findings.push(finding);
        if self.findings.len() > MAX_FINDINGS {
            self.findings.remove(0);
        }
    }

    #[must_use]
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }

    /// The findings as text, one per line (for the judge and after a compaction).
    #[must_use]
    pub fn render(&self) -> String {
        self.findings
            .iter()
            .map(|f| {
                if f.source.is_empty() {
                    format!("- {}: {}", f.key, f.value)
                } else {
                    format!("- {}: {} (from {})", f.key, f.value, f.source)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_saved_again_replaces_the_value() {
        let mut m = WorkingMemory::new();
        m.save("price", "120.000 ₫", "http://shop/a", 3);
        m.save("stock", "4", "", 4);
        m.save("price", "99.000 ₫", "http://shop/b", 7);
        assert_eq!(m.findings().len(), 2);
        assert_eq!(
            m.render(),
            "- price: 99.000 ₫ (from http://shop/b)\n- stock: 4"
        );
    }

    #[test]
    fn memory_is_bounded() {
        let mut m = WorkingMemory::new();
        for i in 0..80 {
            m.save(&format!("k{i}"), &"x".repeat(5_000), "", i);
        }
        assert_eq!(m.findings().len(), MAX_FINDINGS);
        assert_eq!(m.findings()[0].key, "k30");
        assert_eq!(m.findings()[0].value.chars().count(), MAX_CHARS + 1);
    }
}
