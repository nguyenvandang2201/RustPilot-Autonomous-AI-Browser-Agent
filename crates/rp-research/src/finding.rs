//! What research collects: findings, each tied to a quote on a page the task visited.

use serde::{Deserialize, Serialize};

/// One fact read on one page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    /// The fact in one sentence, in the words of the researcher.
    pub claim: String,
    /// Words copied from the page that support the claim (checked against the page text).
    pub evidence_quote: String,
    pub source_url: String,
    #[serde(default)]
    pub source_title: String,
    /// Seconds since the Unix epoch.
    pub retrieved_at: u64,
    /// How sure the researcher is that the quote supports the claim, 0 to 1.
    pub confidence: f32,
    /// The sub-question it answers, when the research was split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subquestion: Option<String>,
    /// The agent that recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// A quote and its page, behind a claim after duplicates were merged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub quote: String,
    pub source_url: String,
    #[serde(default)]
    pub source_title: String,
    pub retrieved_at: u64,
    pub confidence: f32,
}

/// A claim with every finding that said it (from one or more pages).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Claim {
    pub text: String,
    pub evidence: Vec<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subquestion: Option<String>,
    /// Combined confidence, 0 to 1 (see [`crate::rank`]).
    pub confidence: f32,
    /// Set when another claim disagrees with this one.
    #[serde(default)]
    pub disputed: bool,
}

impl Claim {
    /// Every page behind the claim, without repeats, in order.
    #[must_use]
    pub fn sources(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for e in &self.evidence {
            if !out.contains(&e.source_url.as_str()) {
                out.push(&e.source_url);
            }
        }
        out
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` for seconds since the Unix epoch.
#[must_use]
pub fn iso8601(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Seconds since the Unix epoch, now.
#[must_use]
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(1_798_000_000), "2026-12-23T04:26:40Z");
    }
}
