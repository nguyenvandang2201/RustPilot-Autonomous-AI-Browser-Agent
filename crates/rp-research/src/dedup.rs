//! Merging findings that say the same thing into one claim with several sources.
//!
//! The result does not depend on the order the findings came in: they are sorted into a
//! canonical order before they are grouped, and every group and list is sorted after.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use rp_memory::embed::STOP_WORDS;
use rp_perception::normalize::words;

use crate::finding::{Claim, Evidence, Finding};

/// The words and the numbers of a claim, compared to group and to find conflicts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Features {
    pub words: BTreeSet<String>,
    pub numbers: BTreeSet<String>,
}

/// The numbers in a text, with `,` and `.` inside a number both written `.` (so the
/// Vietnamese `2,4` and the English `2.4` are the same, and so are `1.180` and `1,180`).
pub(crate) fn numbers(text: &str) -> BTreeSet<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = BTreeSet::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_digit() {
            cur.push(c);
        } else if matches!(c, ',' | '.')
            && !cur.is_empty()
            && chars.get(i + 1).is_some_and(char::is_ascii_digit)
        {
            cur.push('.');
        } else if !cur.is_empty() {
            out.insert(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.insert(cur);
    }
    out
}

pub(crate) fn features(text: &str) -> Features {
    let mut f = Features {
        words: BTreeSet::new(),
        numbers: numbers(text),
    };
    for w in words(text) {
        if !w.chars().any(|c| c.is_ascii_digit()) && !STOP_WORDS.contains(&w.as_str()) {
            f.words.insert(w);
        }
    }
    f
}

/// Whether two sets of numbers can describe the same fact: one holds all of the other's
/// (`2,4 triệu` and `2,4 triệu (2025)`).
pub(crate) fn numbers_agree(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    a.is_subset(b) || b.is_subset(a)
}

/// Shared words over all words (0 when both are empty).
pub(crate) fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f32 / union as f32
    }
}

/// How alike two claims' words must be to be merged (with the same numbers).
pub const SAME_CLAIM: f32 = 0.6;

fn canonical(a: &Finding, b: &Finding) -> Ordering {
    let key = |f: &Finding| (words(&f.claim).join(" "), f.subquestion.clone());
    key(a)
        .cmp(&key(b))
        .then_with(|| a.source_url.cmp(&b.source_url))
        .then_with(|| a.evidence_quote.cmp(&b.evidence_quote))
        .then_with(|| b.confidence.total_cmp(&a.confidence))
        .then_with(|| a.claim.cmp(&b.claim))
        .then_with(|| a.source_title.cmp(&b.source_title))
        .then_with(|| a.retrieved_at.cmp(&b.retrieved_at))
}

/// Combined confidence of independent sources: 1 - Π(1 - cᵢ), using each page's best.
pub(crate) fn combine(evidence: &[Evidence]) -> f32 {
    let mut best: Vec<(&str, f32)> = Vec::new();
    for e in evidence {
        let c = e.confidence.clamp(0.0, 1.0);
        match best.iter_mut().find(|(u, _)| *u == e.source_url) {
            Some((_, b)) => *b = b.max(c),
            None => best.push((&e.source_url, c)),
        }
    }
    let miss: f32 = best.iter().map(|(_, c)| 1.0 - c).product();
    (1.0 - miss).min(0.99)
}

/// Groups findings into claims. Numbers that agree and words alike enough ([`SAME_CLAIM`])
/// make one claim, whichever sub-question found them; a page quoted twice counts once.
#[must_use]
pub fn dedup(findings: &[Finding]) -> Vec<Claim> {
    let mut sorted: Vec<&Finding> = findings.iter().collect();
    sorted.sort_by(|a, b| canonical(a, b));

    struct Group<'a> {
        head: Features,
        members: Vec<&'a Finding>,
    }
    let mut groups: Vec<Group<'_>> = Vec::new();
    for f in sorted {
        let feat = features(&f.claim);
        let found = groups.iter_mut().find(|g| {
            numbers_agree(&g.head.numbers, &feat.numbers)
                && g.head.numbers.is_empty() == feat.numbers.is_empty()
                && (jaccard(&g.head.words, &feat.words) >= SAME_CLAIM
                    || (g.head.words.is_empty() && feat.words.is_empty()))
        });
        match found {
            Some(g) => g.members.push(f),
            None => groups.push(Group {
                head: feat,
                members: vec![f],
            }),
        }
    }

    let mut claims: Vec<Claim> = groups
        .into_iter()
        .map(|g| {
            // The wording of the most confident finding (ties: the shortest, then A–Z).
            let head = g.members.iter().min_by(|a, b| {
                b.confidence
                    .total_cmp(&a.confidence)
                    .then(a.claim.len().cmp(&b.claim.len()))
                    .then(a.claim.cmp(&b.claim))
                    .then(a.subquestion.cmp(&b.subquestion))
            });
            let text = head.map(|f| f.claim.trim().to_owned()).unwrap_or_default();
            let subquestion = head.and_then(|f| f.subquestion.clone());
            let mut evidence: Vec<Evidence> = Vec::new();
            for f in &g.members {
                if evidence
                    .iter()
                    .any(|e| e.source_url == f.source_url && e.quote == f.evidence_quote)
                {
                    continue;
                }
                evidence.push(Evidence {
                    quote: f.evidence_quote.trim().to_owned(),
                    source_url: f.source_url.clone(),
                    source_title: f.source_title.clone(),
                    retrieved_at: f.retrieved_at,
                    confidence: f.confidence,
                });
            }
            evidence.sort_by(|a, b| a.source_url.cmp(&b.source_url).then(a.quote.cmp(&b.quote)));
            let confidence = combine(&evidence);
            Claim {
                text,
                evidence,
                subquestion,
                confidence,
                disputed: false,
            }
        })
        .collect();
    claims.sort_by(|a, b| {
        a.subquestion
            .cmp(&b.subquestion)
            .then(b.confidence.total_cmp(&a.confidence))
            .then(a.text.cmp(&b.text))
    });
    claims
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    pub(crate) fn finding(claim: &str, url: &str, quote: &str, c: f32) -> Finding {
        Finding {
            claim: claim.into(),
            evidence_quote: quote.into(),
            source_url: url.into(),
            source_title: String::new(),
            retrieved_at: 1,
            confidence: c,
            subquestion: None,
            agent: None,
        }
    }

    fn sample() -> Vec<Finding> {
        vec![
            finding(
                "Lanh Hải có dân số 2,4 triệu người",
                "https://a.test/",
                "dân số 2,4 triệu",
                0.8,
            ),
            finding(
                "Dân số Lanh Hải là 2,4 triệu người",
                "https://b.test/",
                "2,4 triệu dân",
                0.6,
            ),
            finding(
                "Lanh Hải có dân số 2,4 triệu người",
                "https://a.test/",
                "dân số 2,4 triệu",
                0.8,
            ),
            finding(
                "Lanh Hải có dân số 3,1 triệu người",
                "https://c.test/",
                "3,1 triệu",
                0.5,
            ),
            finding(
                "Cảng Lanh Hải đón 14 triệu tấn hàng",
                "https://a.test/",
                "14 triệu tấn",
                0.7,
            ),
        ]
    }

    #[test]
    fn reads_numbers_with_decimal_marks() {
        let n = numbers("2,4 triệu người năm 2025, diện tích 1.180 km² và 3.");
        assert_eq!(
            n.into_iter().collect::<Vec<_>>(),
            vec!["1.180", "2.4", "2025", "3"]
        );
        assert_eq!(numbers("2.4 million"), numbers("2,4 triệu"));
    }

    #[test]
    fn merges_the_same_claim_from_several_pages() {
        let claims = dedup(&sample());
        assert_eq!(claims.len(), 3, "{claims:#?}");
        let pop = &claims[0];
        assert_eq!(pop.text, "Lanh Hải có dân số 2,4 triệu người");
        assert_eq!(pop.sources(), vec!["https://a.test/", "https://b.test/"]);
        assert!((pop.confidence - (1.0 - 0.2 * 0.4)).abs() < 1e-5);
        assert!(
            claims.iter().any(|c| c.text.contains("3,1")),
            "other numbers stay apart"
        );
    }

    proptest! {
        #[test]
        fn input_order_does_not_change_the_result(seed in any::<u64>()) {
            let mut items = sample();
            items.push(finding("Cảng Lanh Hải nhận 14 triệu tấn hàng", "https://d.test/", "14 triệu tấn hàng", 0.7));
            items.push(finding("Kova was founded in 2014", "https://k.test/", "founded in 2014", 0.9));
            let want = dedup(&items);
            // Fisher–Yates with a small generator.
            let mut s = seed | 1;
            for i in (1..items.len()).rev() {
                s ^= s << 13; s ^= s >> 7; s ^= s << 17;
                let j = usize::try_from(s % (i as u64 + 1)).unwrap();
                items.swap(i, j);
            }
            prop_assert_eq!(dedup(&items), want);
        }
    }
}
