//! Research mode: multi-source extraction, deduplication, citations and synthesis.
//!
//! The pieces, in the order a research task uses them:
//!
//! - [`plan`]: the question split into sub-questions with search terms.
//! - [`extract`]: the researcher's tools. `record_finding` takes the source from the open
//!   page (never from the model), checks that the task visited it and that the quote is on
//!   it; `extract_structured` turns a page into JSON of a given schema.
//! - [`blackboard`]: the findings of every agent of the task, shared.
//! - [`dedup`], [`conflict`], [`rank`]: findings merged into claims, claims that disagree,
//!   and how far each source is trusted.
//! - [`synthesize`]: the report; each sentence names its claims and the citations `[n]` are
//!   worked out from them.
//! - [`review`]: sentences not supported by their quotes are taken out.
//! - [`citations`]: Markdown, JSON and CSV, and the check that every cited URL was visited.
//! - [`robots`]: robots.txt rules, which the orchestrator applies before each navigation.
//!
//! Everything read on the web stays untrusted: it reaches other agents' prompts only inside
//! data blocks ([`text::untrusted`]).

pub mod blackboard;
pub mod citations;
pub mod conflict;
pub mod dedup;
pub mod extract;
pub mod finding;
pub mod plan;
pub mod rank;
pub mod review;
pub mod robots;
pub mod synthesize;
pub mod text;

pub use blackboard::Blackboard;
pub use citations::{CitationCheck, check_citations, to_csv, to_json, to_markdown};
pub use conflict::Conflict;
pub use dedup::dedup;
pub use extract::{ExtractStructured, RecordFinding};
pub use finding::{Claim, Evidence, Finding};
pub use plan::{PlanLimits, ResearchPlan, SubQuestion, make_plan};
pub use rank::Source;
pub use robots::Robots;
pub use synthesize::{Report, Section, Sentence};

use rp_llm::{LlmProvider, ModelSettings, Usage};

/// Claims, their sources and their conflicts, from raw findings.
#[derive(Debug, Clone)]
pub struct Analysis {
    pub claims: Vec<Claim>,
    pub sources: Vec<Source>,
    pub conflicts: Vec<Conflict>,
}

/// Merges duplicates, finds conflicts and ranks sources and claims.
#[must_use]
pub fn analyze(findings: &[Finding]) -> Analysis {
    let mut claims = dedup(findings);
    let mut conflicts = conflict::find_conflicts(&mut claims);
    let sources = rank::rank(&mut claims, &mut conflicts);
    Analysis {
        claims,
        sources,
        conflicts,
    }
}

/// How the report is written.
#[derive(Debug, Clone)]
pub struct ReportOptions {
    /// The synthesizer; `None` writes the report without a model.
    pub writer: Option<ModelSettings>,
    /// The reviewer; `None` skips the review.
    pub reviewer: Option<ModelSettings>,
}

/// Synthesizer then reviewer: the finished report, and what the model calls used.
pub async fn write_report(
    llm: &dyn LlmProvider,
    question: &str,
    findings: &[Finding],
    opts: &ReportOptions,
) -> (Report, Usage) {
    let a = analyze(findings);
    let mut usage = Usage::default();
    let mut notes = Vec::new();
    let sections = match &opts.writer {
        Some(settings) => {
            let s = synthesize::synthesize(llm, settings, question, &a.claims, &a.conflicts).await;
            usage.add(&s.usage);
            if let Some(why) = s.fallback {
                notes.push(format!("The report lists the claims one by one: {why}."));
            }
            if s.dropped > 0 {
                notes.push(format!(
                    "{} sentence(s) of the writer without a valid citation were left out.",
                    s.dropped
                ));
            }
            s.sections
        }
        None => synthesize::fallback_sections(&a.claims, &a.conflicts),
    };
    let mut report = Report::new(question, sections, a.claims, a.sources, a.conflicts);
    report.notes = notes;
    if let Some(settings) = &opts.reviewer {
        let r = review::review(llm, settings, &report).await;
        usage.add(&r.usage);
        review::apply(&mut report, &r);
    }
    // Sources no remaining sentence cites stay listed: the claims table cites them.
    (report, usage)
}
