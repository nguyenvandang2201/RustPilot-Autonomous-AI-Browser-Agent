//! Claims that disagree: about the same thing, with different numbers.

use serde::{Deserialize, Serialize};

use crate::dedup::{features, jaccard, numbers_agree};
use crate::finding::Claim;

/// How alike the words of two claims must be to be about the same thing.
pub const SAME_SUBJECT: f32 = 0.5;

/// Two claims (indexes into the claim list) that cannot both be true.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Conflict {
    pub a: usize,
    pub b: usize,
    pub reason: String,
}

/// Finds pairs of claims on the same subject whose numbers differ, and marks them
/// `disputed`. Claims of different sub-questions are compared too: sources disagree across
/// them as well.
pub fn find_conflicts(claims: &mut [Claim]) -> Vec<Conflict> {
    let feats: Vec<_> = claims.iter().map(|c| features(&c.text)).collect();
    let mut out = Vec::new();
    for i in 0..claims.len() {
        for j in i + 1..claims.len() {
            let (a, b) = (&feats[i], &feats[j]);
            if a.numbers.is_empty() || b.numbers.is_empty() || numbers_agree(&a.numbers, &b.numbers)
            {
                continue;
            }
            if jaccard(&a.words, &b.words) < SAME_SUBJECT {
                continue;
            }
            let only_a: Vec<&str> = a
                .numbers
                .difference(&b.numbers)
                .map(String::as_str)
                .collect();
            let only_b: Vec<&str> = b
                .numbers
                .difference(&a.numbers)
                .map(String::as_str)
                .collect();
            out.push(Conflict {
                a: i,
                b: j,
                reason: format!(
                    "different numbers: {} vs {}",
                    only_a.join(", "),
                    only_b.join(", ")
                ),
            });
        }
    }
    for c in &out {
        claims[c.a].disputed = true;
        claims[c.b].disputed = true;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dedup::dedup;
    use crate::finding::Finding;

    fn f(claim: &str, url: &str) -> Finding {
        Finding {
            claim: claim.into(),
            evidence_quote: claim.into(),
            source_url: url.into(),
            source_title: String::new(),
            retrieved_at: 0,
            confidence: 0.7,
            subquestion: None,
            agent: None,
        }
    }

    #[test]
    fn different_numbers_on_the_same_subject_conflict() {
        let mut claims = dedup(&[
            f("Dân số Lanh Hải là 2,4 triệu người", "https://a.test/"),
            f("Dân số Lanh Hải là 3,1 triệu người", "https://b.test/"),
            f(
                "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm",
                "https://a.test/",
            ),
            f("Kova Robotics was founded in 2014", "https://k.test/"),
        ]);
        let conflicts = find_conflicts(&mut claims);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        let c = &conflicts[0];
        assert!(claims[c.a].text.contains("Dân số") && claims[c.b].text.contains("Dân số"));
        assert!(c.reason.contains("different numbers"), "{}", c.reason);
        assert_eq!(claims.iter().filter(|c| c.disputed).count(), 2);
    }
}
