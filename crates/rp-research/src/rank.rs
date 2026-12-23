//! How much a source is trusted, and the order claims are reported in.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::conflict::Conflict;
use crate::finding::Claim;

/// One page cited by the report, numbered `[n]` from 1 in [`crate::Report::sources`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub url: String,
    pub title: String,
    pub domain: String,
    /// 0 to 1: kind of site, claims other pages confirm, claims that are disputed.
    pub score: f32,
    /// Claims this page supports.
    pub claims: usize,
}

/// The host of a URL without `www.` (empty when there is none).
#[must_use]
pub fn domain(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .map(|h| h.trim_start_matches("www.").to_ascii_lowercase())
        .unwrap_or_default()
}

/// What the kind of site says about it: public bodies and universities first.
#[must_use]
pub fn site_prior(url: &str) -> f32 {
    let d = domain(url);
    let tld_bonus = if [".gov", ".gov.vn", ".edu", ".edu.vn", ".int", ".mil"]
        .iter()
        .any(|s| d.ends_with(s))
    {
        0.25
    } else if d.ends_with(".org") || d.ends_with(".org.vn") || d.contains("wikipedia.") {
        0.1
    } else {
        0.0
    };
    let https = if url.starts_with("https://") {
        0.05
    } else {
        0.0
    };
    0.5 + tld_bonus + https
}

/// Scores the sources of `claims` and returns them best first; scales each claim's
/// confidence by its sources and sorts the claims best first (the indexes in `conflicts`
/// are updated to match).
pub fn rank(claims: &mut Vec<Claim>, conflicts: &mut [Conflict]) -> Vec<Source> {
    let mut sources: Vec<Source> = Vec::new();
    for c in claims.iter() {
        let corroborated = c.sources().len() > 1;
        for url in c.sources() {
            let i = match sources.iter().position(|s| s.url == url) {
                Some(i) => i,
                None => {
                    let title = c
                        .evidence
                        .iter()
                        .find(|e| e.source_url == url && !e.source_title.is_empty())
                        .map(|e| e.source_title.clone())
                        .unwrap_or_default();
                    sources.push(Source {
                        url: url.to_owned(),
                        title,
                        domain: domain(url),
                        score: site_prior(url),
                        claims: 0,
                    });
                    sources.len() - 1
                }
            };
            let s = &mut sources[i];
            s.claims += 1;
            if corroborated {
                s.score += 0.05;
            }
        }
    }
    // A disputed claim with fewer sources than the claim it disagrees with costs its pages.
    for conflict in conflicts.iter() {
        let (a, b) = (&claims[conflict.a], &claims[conflict.b]);
        let weaker = match a.sources().len().cmp(&b.sources().len()) {
            std::cmp::Ordering::Less => a,
            std::cmp::Ordering::Greater => b,
            std::cmp::Ordering::Equal => continue,
        };
        for url in weaker.sources() {
            if let Some(s) = sources.iter_mut().find(|s| s.url == url) {
                s.score -= 0.15;
            }
        }
    }
    for s in &mut sources {
        s.score = s.score.clamp(0.05, 0.99);
    }
    for c in claims.iter_mut() {
        let best = c
            .sources()
            .iter()
            .filter_map(|u| sources.iter().find(|s| s.url == *u))
            .map(|s| s.score)
            .fold(0.0f32, f32::max);
        c.confidence = (c.confidence * (0.5 + best / 2.0)).clamp(0.0, 0.99);
    }

    // Sort claims, keeping track of where each went for the conflict indexes.
    let mut order: Vec<usize> = (0..claims.len()).collect();
    order.sort_by(|&i, &j| {
        claims[i]
            .subquestion
            .cmp(&claims[j].subquestion)
            .then(claims[j].confidence.total_cmp(&claims[i].confidence))
            .then(claims[i].text.cmp(&claims[j].text))
    });
    let mut new_index = vec![0; claims.len()];
    for (new, &old) in order.iter().enumerate() {
        new_index[old] = new;
    }
    let mut taken: Vec<Option<Claim>> = std::mem::take(claims).into_iter().map(Some).collect();
    *claims = order.iter().filter_map(|&i| taken[i].take()).collect();
    for c in conflicts.iter_mut() {
        let (a, b) = (new_index[c.a], new_index[c.b]);
        (c.a, c.b) = (a.min(b), a.max(b));
    }

    sources.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.url.cmp(&b.url)));
    sources
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conflict::find_conflicts;
    use crate::dedup::dedup;
    use crate::finding::Finding;

    fn f(claim: &str, url: &str) -> Finding {
        Finding {
            claim: claim.into(),
            evidence_quote: claim.into(),
            source_url: url.into(),
            source_title: format!("Title of {url}"),
            retrieved_at: 0,
            confidence: 0.8,
            subquestion: None,
            agent: None,
        }
    }

    #[test]
    fn corroborated_official_sources_rank_first() {
        let mut claims = dedup(&[
            f(
                "Dân số Lanh Hải là 2,4 triệu người",
                "https://thongke.gov.vn/lanh",
            ),
            f(
                "Dân số Lanh Hải là 2,4 triệu người",
                "https://wiki.example.org/lanh",
            ),
            f(
                "Dân số Lanh Hải là 3,1 triệu người",
                "http://blog.example.com/lanh",
            ),
        ]);
        let mut conflicts = find_conflicts(&mut claims);
        let sources = rank(&mut claims, &mut conflicts);
        assert_eq!(sources[0].domain, "thongke.gov.vn");
        assert_eq!(sources.last().unwrap().domain, "blog.example.com");
        assert!(sources.last().unwrap().score < 0.5);
        assert!(claims[0].text.contains("2,4"));
        assert!(claims[0].confidence > claims[1].confidence);
        let c = &conflicts[0];
        assert!(claims[c.a].text.contains("2,4") && claims[c.b].text.contains("3,1"));
        assert_eq!(sources[0].title, "Title of https://thongke.gov.vn/lanh");
    }
}
