//! The report as Markdown, JSON and CSV, and the check that every cited page was visited.

use serde_json::{Value, json};

use crate::finding::iso8601;
use crate::synthesize::Report;

/// Text from the web made safe inside Markdown: no HTML, no links of its own, one line.
fn md(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace('|', "\\|")
}

/// A URL inside `(...)` of a Markdown link.
fn md_url(url: &str) -> String {
    url.replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('<', "%3C")
        .replace('>', "%3E")
}

fn marks(cites: &[usize]) -> String {
    cites.iter().map(|n| format!("[{n}]")).collect()
}

/// The report in Markdown. Each sentence ends with its citations `[n]`.
#[must_use]
pub fn to_markdown(report: &Report) -> String {
    let mut out = format!("# {}\n\n", md(&report.question));
    out.push_str(&format!(
        "_Research report, {}. {} source(s), {} claim(s){}._\n",
        iso8601(report.generated_at),
        report.sources.len(),
        report.claims.len(),
        report
            .faithfulness
            .map(|f| format!(", reviewed: {:.0}% of sentences supported", f * 100.0))
            .unwrap_or_default()
    ));
    if report.sections.is_empty() {
        out.push_str("\nNo answer could be supported by the sources found.\n");
    }
    for s in &report.sections {
        if !s.heading.is_empty() {
            out.push_str(&format!("\n## {}\n", md(&s.heading)));
        }
        out.push('\n');
        let line: Vec<String> = s
            .sentences
            .iter()
            .map(|x| {
                let text = md(&x.text);
                let cites = marks(&report.cites(x));
                // The citation goes before the final period: "… 2,4 triệu [1]."
                match text.strip_suffix(['.', '!', '?']) {
                    Some(head) => format!("{head} {cites}{}", &text[head.len()..]),
                    None => format!("{text} {cites}"),
                }
            })
            .collect();
        out.push_str(&line.join(" "));
        out.push('\n');
    }
    if !report.conflicts.is_empty() {
        out.push_str("\n## Conflicts between sources\n\n");
        for k in &report.conflicts {
            let (a, b) = (&report.claims[k.a], &report.claims[k.b]);
            out.push_str(&format!(
                "- \"{}\" {} vs \"{}\" {} ({})\n",
                md(&a.text),
                marks(&report.claim_cites(a)),
                md(&b.text),
                marks(&report.claim_cites(b)),
                md(&k.reason)
            ));
        }
    }
    if !report.claims.is_empty() {
        out.push_str("\n## Claims\n\n| # | Claim | Confidence | Sources |\n|---|---|---|---|\n");
        for (i, c) in report.claims.iter().enumerate() {
            out.push_str(&format!(
                "| C{} | {}{} | {:.0}% | {} |\n",
                i + 1,
                md(&c.text),
                if c.disputed { " (disputed)" } else { "" },
                c.confidence * 100.0,
                marks(&report.claim_cites(c))
            ));
        }
    }
    if !report.sources.is_empty() {
        out.push_str("\n## Sources\n\n");
        for (i, s) in report.sources.iter().enumerate() {
            let retrieved = report
                .claims
                .iter()
                .flat_map(|c| &c.evidence)
                .filter(|e| e.source_url == s.url)
                .map(|e| e.retrieved_at)
                .min()
                .map(|t| format!(", retrieved {}", &iso8601(t)[..10]))
                .unwrap_or_default();
            let title = if s.title.is_empty() {
                &s.domain
            } else {
                &s.title
            };
            out.push_str(&format!(
                "{}. [{}]({}) — {}, trust {:.2}{}\n",
                i + 1,
                md(title),
                md_url(&s.url),
                md(&s.domain),
                s.score,
                retrieved
            ));
        }
    }
    if !report.notes.is_empty() {
        out.push_str("\n## Notes\n\n");
        for n in &report.notes {
            out.push_str(&format!("- {}\n", md(n)));
        }
    }
    out
}

/// The report as JSON: the [`Report`] fields, plus `cites` (source numbers) on every
/// sentence and claim.
#[must_use]
pub fn to_json(report: &Report) -> Value {
    let mut v = serde_json::to_value(report).unwrap_or(Value::Null);
    if let Some(sections) = v["sections"].as_array_mut() {
        for (s, section) in sections.iter_mut().zip(&report.sections) {
            if let Some(list) = s["sentences"].as_array_mut() {
                for (x, sentence) in list.iter_mut().zip(&section.sentences) {
                    x["cites"] = json!(report.cites(sentence));
                }
            }
        }
    }
    if let Some(claims) = v["claims"].as_array_mut() {
        for (x, claim) in claims.iter_mut().zip(&report.claims) {
            x["cites"] = json!(report.claim_cites(claim));
        }
    }
    v["generated_at_iso"] = json!(iso8601(report.generated_at));
    v
}

/// One CSV field, quoted, and made inert for spreadsheets (a leading `=`, `+`, `-` or `@`
/// would start a formula).
fn csv_field(text: &str) -> String {
    let mut t = text.replace(['\r', '\n'], " ");
    if t.starts_with(['=', '+', '-', '@', '\t']) {
        t.insert(0, '\'');
    }
    format!("\"{}\"", t.replace('"', "\"\""))
}

/// One row per claim and page: the claim, its confidence, the page and the quote.
#[must_use]
pub fn to_csv(report: &Report) -> String {
    let mut out = String::from(
        "claim_id,claim,confidence,disputed,source_number,source_url,source_title,quote,retrieved_at\n",
    );
    for (i, c) in report.claims.iter().enumerate() {
        for e in &c.evidence {
            let n = report
                .sources
                .iter()
                .position(|s| s.url == e.source_url)
                .map(|n| (n + 1).to_string())
                .unwrap_or_default();
            out.push_str(&format!(
                "C{},{},{:.2},{},{},{},{},{},{}\n",
                i + 1,
                csv_field(&c.text),
                c.confidence,
                c.disputed,
                n,
                csv_field(&e.source_url),
                csv_field(&e.source_title),
                csv_field(&e.quote),
                iso8601(e.retrieved_at)
            ));
        }
    }
    out
}

/// The same page for comparing: no fragment, no trailing slash, lowercase scheme and host.
#[must_use]
pub fn same_page_key(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) => {
            u.set_fragment(None);
            let s = u.to_string();
            s.strip_suffix('/').unwrap_or(&s).to_owned()
        }
        Err(_) => url.trim().trim_end_matches('/').to_owned(),
    }
}

/// Cited pages that are not in `visited` (the task's history): each is a made-up citation.
/// Also checks that every sentence of the report cites at least one page.
#[must_use]
pub fn check_citations(report: &Report, visited: &[String]) -> CitationCheck {
    let seen: Vec<String> = visited.iter().map(|u| same_page_key(u)).collect();
    let not_visited: Vec<String> = report
        .sources
        .iter()
        .filter(|s| !seen.contains(&same_page_key(&s.url)))
        .map(|s| s.url.clone())
        .collect();
    let uncited = report
        .sentences()
        .filter(|(_, _, s)| report.cites(s).is_empty())
        .count();
    let total = report.sentences().count();
    CitationCheck {
        not_visited,
        uncited,
        total,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitationCheck {
    /// Cited URLs that the task never opened.
    pub not_visited: Vec<String>,
    /// Sentences without a citation.
    pub uncited: usize,
    pub total: usize,
}

impl CitationCheck {
    #[must_use]
    pub fn ok(&self) -> bool {
        self.not_visited.is_empty() && self.uncited == 0
    }
}
