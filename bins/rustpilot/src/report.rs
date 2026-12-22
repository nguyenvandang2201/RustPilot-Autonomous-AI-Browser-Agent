//! The eval report: success rate with a confidence interval, steps, tokens, cost per completed
//! task, and why runs failed.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use rp_agent::RunStats;
use rp_core::{FailureKind, TaskStatus};
use rp_llm::Usage;
use serde::Serialize;

/// One run of one task.
#[derive(Debug, Clone, Serialize)]
pub struct RunRecord {
    pub id: String,
    /// 1-based: the n-th run of the suite.
    pub run: u32,
    pub passed: bool,
    pub status: TaskStatus,
    pub failed_checks: Vec<String>,
    pub steps: u32,
    /// Everything the run cost (judge and helpers included).
    pub usage: Usage,
    #[serde(skip)]
    pub stats: RunStats,
    pub seconds: f64,
    pub trace: String,
    /// The harness itself failed (Chrome did not start, a cassette is missing…).
    pub harness_error: Option<String>,
}

/// Why a run did not pass, coarse enough to count.
#[must_use]
pub fn failure_class(r: &RunRecord) -> &'static str {
    if r.passed {
        return "passed";
    }
    if r.harness_error.is_some() {
        return "harness_error";
    }
    match &r.status {
        // The agent finished but the answer or the page was wrong.
        TaskStatus::Succeeded => "wrong_result",
        TaskStatus::Failed { reason } => match reason {
            FailureKind::StepBudgetExceeded => "step_budget",
            FailureKind::TimeBudgetExceeded => "time_budget",
            FailureKind::CostBudgetExceeded => "cost_budget",
            FailureKind::JudgeRejected { .. } => "judge_rejected",
            FailureKind::LlmError { .. } => "llm_error",
            FailureKind::BrowserCrashed { .. } => "browser_crash",
            FailureKind::Refused => "refused",
            FailureKind::MaxTokens => "max_tokens",
            FailureKind::Cancelled | FailureKind::Interrupted { .. } => "cancelled",
        },
        TaskStatus::Running => "other",
    }
}

/// The Wilson score interval for `k` successes in `n` trials, at 95%.
#[must_use]
pub fn wilson(k: usize, n: usize) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let z = 1.959_964_f64;
    let (k, n) = (k as f64, n as f64);
    let p = k / n;
    let denom = 1.0 + z * z / n;
    let centre = (p + z * z / (2.0 * n)) / denom;
    let half = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / denom;
    ((centre - half).max(0.0), (centre + half).min(1.0))
}

fn mean(xs: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = xs.fold((0.0, 0usize), |(s, n), x| (s + x, n + 1));
    (n > 0).then(|| sum / n as f64)
}

fn sd(xs: &[f64]) -> f64 {
    let Some(m) = mean(xs.iter().copied()) else {
        return 0.0;
    };
    if xs.len() < 2 {
        return 0.0;
    }
    (xs.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (xs.len() - 1) as f64).sqrt()
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskSummary {
    pub id: String,
    pub runs: usize,
    pub passed: usize,
    pub mean_steps: f64,
    pub mean_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub suite: String,
    pub model: String,
    pub runs: u32,
    pub total: usize,
    pub passed: usize,
    pub success_rate: f64,
    /// 95% Wilson interval over all task runs.
    pub ci95: (f64, f64),
    /// Success rate of each run of the suite, and their spread.
    pub per_run_success: Vec<f64>,
    pub per_run_sd: f64,
    pub mean_steps: f64,
    pub mean_steps_passed: Option<f64>,
    pub tokens: Usage,
    /// Cache reads over all input tokens (fresh, cache reads and cache writes).
    pub cache_read_ratio: Option<f64>,
    pub cost_usd: f64,
    pub cost_per_success_usd: Option<f64>,
    /// Shares of the cost spent on the evaluator and on helpers (planner, find, hints).
    pub judge_cost_share: Option<f64>,
    pub helper_cost_share: Option<f64>,
    /// Recoverable action failures, and the share followed by a successful turn.
    pub action_failures: u64,
    pub recovery_rate: Option<f64>,
    pub loops_detected: u64,
    /// Loop signals in runs that passed: a proxy for false alarms.
    pub loops_in_passed_runs: u64,
    pub replans: u64,
    pub llm_retries: u64,
    pub compactions: u64,
    pub failure_classes: BTreeMap<String, usize>,
    pub tasks: Vec<TaskSummary>,
}

#[must_use]
pub fn summarize(suite: &str, model: &str, runs: u32, records: &[RunRecord]) -> Summary {
    let total = records.len();
    let passed = records.iter().filter(|r| r.passed).count();
    let mut tokens = Usage::default();
    let (mut judge, mut helper) = (0.0, 0.0);
    let (mut failures, mut recovered) = (0u64, 0u64);
    let (mut loops, mut loops_ok, mut replans, mut retries, mut compactions) = (0, 0, 0, 0, 0);
    let mut classes: BTreeMap<String, usize> = BTreeMap::new();
    for r in records {
        tokens.add(&r.usage);
        judge += r.stats.judge_usage.cost_usd;
        helper += r.stats.helper_usage.cost_usd;
        failures += u64::from(r.stats.failures);
        recovered += u64::from(r.stats.recovered);
        loops += u64::from(r.stats.loops_detected);
        if r.passed {
            loops_ok += u64::from(r.stats.loops_detected);
        }
        replans += u64::from(r.stats.replans);
        retries += u64::from(r.stats.llm_retries);
        compactions += u64::from(r.stats.compactions);
        if !r.passed {
            *classes.entry(failure_class(r).to_owned()).or_default() += 1;
        }
    }
    let per_run_success: Vec<f64> = (1..=runs)
        .filter_map(|run| {
            let rs: Vec<&RunRecord> = records.iter().filter(|r| r.run == run).collect();
            (!rs.is_empty())
                .then(|| rs.iter().filter(|r| r.passed).count() as f64 / rs.len() as f64)
        })
        .collect();
    let all_input = tokens.input_tokens + tokens.cache_read_tokens + tokens.cache_write_tokens;
    let cost = tokens.cost_usd;
    let share = |x: f64| (cost > 0.0).then(|| x / cost);

    let mut ids: Vec<&str> = Vec::new();
    for r in records {
        if !ids.contains(&r.id.as_str()) {
            ids.push(&r.id);
        }
    }
    let tasks = ids
        .into_iter()
        .map(|id| {
            let rs: Vec<&RunRecord> = records.iter().filter(|r| r.id == id).collect();
            TaskSummary {
                id: id.to_owned(),
                runs: rs.len(),
                passed: rs.iter().filter(|r| r.passed).count(),
                mean_steps: mean(rs.iter().map(|r| f64::from(r.steps))).unwrap_or(0.0),
                mean_cost_usd: mean(rs.iter().map(|r| r.usage.cost_usd)).unwrap_or(0.0),
            }
        })
        .collect();

    Summary {
        suite: suite.to_owned(),
        model: model.to_owned(),
        runs,
        total,
        passed,
        success_rate: if total == 0 {
            0.0
        } else {
            passed as f64 / total as f64
        },
        ci95: wilson(passed, total),
        per_run_sd: sd(&per_run_success),
        per_run_success,
        mean_steps: mean(records.iter().map(|r| f64::from(r.steps))).unwrap_or(0.0),
        mean_steps_passed: mean(
            records
                .iter()
                .filter(|r| r.passed)
                .map(|r| f64::from(r.steps)),
        ),
        cache_read_ratio: (all_input > 0)
            .then(|| tokens.cache_read_tokens as f64 / all_input as f64),
        tokens,
        cost_usd: cost,
        cost_per_success_usd: (passed > 0).then(|| cost / passed as f64),
        judge_cost_share: share(judge),
        helper_cost_share: share(helper),
        action_failures: failures,
        recovery_rate: (failures > 0).then(|| recovered as f64 / failures as f64),
        loops_detected: loops,
        loops_in_passed_runs: loops_ok,
        replans,
        llm_retries: retries,
        compactions,
        failure_classes: classes,
        tasks,
    }
}

fn pct(x: f64) -> String {
    format!("{:.1}%", x * 100.0)
}

fn opt_pct(x: Option<f64>) -> String {
    x.map_or_else(|| "–".to_owned(), pct)
}

/// The report as Markdown, for people and for pasting into a PR.
#[must_use]
pub fn markdown(s: &Summary, records: &[RunRecord]) -> String {
    let mut m = String::new();
    let _ = writeln!(m, "# Eval: {}\n", s.suite);
    let _ = writeln!(m, "Model profile: `{}` · runs: {}\n", s.model, s.runs);
    let _ = writeln!(m, "| Metric | Value |\n|---|---|");
    let _ = writeln!(
        m,
        "| Success | {}/{} = **{}** (95% CI {}–{}) |",
        s.passed,
        s.total,
        pct(s.success_rate),
        pct(s.ci95.0),
        pct(s.ci95.1)
    );
    if s.per_run_success.len() > 1 {
        let list: Vec<String> = s.per_run_success.iter().map(|x| pct(*x)).collect();
        let _ = writeln!(
            m,
            "| Per run | {} (sd {}) |",
            list.join(", "),
            pct(s.per_run_sd)
        );
    }
    let _ = writeln!(
        m,
        "| Mean steps | {:.1} (passed runs: {}) |",
        s.mean_steps,
        s.mean_steps_passed
            .map_or_else(|| "–".to_owned(), |x| format!("{x:.1}"))
    );
    let t = &s.tokens;
    let _ = writeln!(
        m,
        "| Tokens | input {} · cache read {} · cache write {} · output {} |",
        t.input_tokens, t.cache_read_tokens, t.cache_write_tokens, t.output_tokens
    );
    let _ = writeln!(m, "| Cache read ratio | {} |", opt_pct(s.cache_read_ratio));
    let _ = writeln!(
        m,
        "| Cost | ${:.2} total · {} per completed task |",
        s.cost_usd,
        s.cost_per_success_usd
            .map_or_else(|| "–".to_owned(), |c| format!("${c:.3}"))
    );
    let _ = writeln!(
        m,
        "| Judge / helper share of cost | {} / {} |",
        opt_pct(s.judge_cost_share),
        opt_pct(s.helper_cost_share)
    );
    let _ = writeln!(
        m,
        "| Recovery | {} of {} recoverable action failures |",
        opt_pct(s.recovery_rate),
        s.action_failures
    );
    let _ = writeln!(
        m,
        "| Loops detected | {} ({} in passed runs) · replans {} · API retries {} · compactions {} |",
        s.loops_detected, s.loops_in_passed_runs, s.replans, s.llm_retries, s.compactions
    );

    if !s.failure_classes.is_empty() {
        let _ = writeln!(m, "\n## Failures by class\n\n| Class | Runs |\n|---|---|");
        for (c, n) in &s.failure_classes {
            let _ = writeln!(m, "| {c} | {n} |");
        }
    }

    let _ = writeln!(
        m,
        "\n## Tasks\n\n| Task | Passed | Mean steps | Mean cost |\n|---|---|---|---|"
    );
    for t in &s.tasks {
        let _ = writeln!(
            m,
            "| {} | {}/{} | {:.1} | ${:.3} |",
            t.id, t.passed, t.runs, t.mean_steps, t.mean_cost_usd
        );
    }

    let failed: Vec<&RunRecord> = records.iter().filter(|r| !r.passed).collect();
    if !failed.is_empty() {
        let _ = writeln!(
            m,
            "\n## Failed runs\n\n| Task | Run | Class | Detail |\n|---|---|---|---|"
        );
        for r in failed {
            let detail = r
                .harness_error
                .clone()
                .unwrap_or_else(|| r.failed_checks.join("; "))
                .replace('|', "\\|")
                .replace('\n', " ");
            let detail: String = detail.chars().take(200).collect();
            let _ = writeln!(
                m,
                "| {} | {} | {} | {} |",
                r.id,
                r.run,
                failure_class(r),
                detail
            );
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, run: u32, passed: bool, status: TaskStatus, cost: f64) -> RunRecord {
        RunRecord {
            id: id.into(),
            run,
            passed,
            status,
            failed_checks: if passed {
                vec![]
            } else {
                vec!["AnswerContains(\"x\")".into()]
            },
            steps: if passed { 6 } else { 12 },
            usage: Usage {
                input_tokens: 1_000,
                cache_read_tokens: 8_000,
                cache_write_tokens: 1_000,
                output_tokens: 500,
                cost_usd: cost,
            },
            stats: RunStats {
                judge_usage: Usage {
                    cost_usd: cost / 10.0,
                    ..Usage::default()
                },
                failures: 2,
                recovered: 1,
                loops_detected: u32::from(!passed),
                ..RunStats::default()
            },
            seconds: 30.0,
            trace: String::new(),
            harness_error: None,
        }
    }

    #[test]
    fn wilson_matches_known_values() {
        let (lo, hi) = wilson(35, 50);
        assert!((lo - 0.562).abs() < 0.001, "{lo}");
        assert!((hi - 0.809).abs() < 0.001, "{hi}");
        assert_eq!(wilson(0, 0), (0.0, 1.0));
        let (lo, hi) = wilson(10, 10);
        assert!(hi > 0.999 && lo > 0.69 && lo < 0.73, "{lo} {hi}");
    }

    #[test]
    fn failures_are_classified() {
        let budget = TaskStatus::Failed {
            reason: FailureKind::StepBudgetExceeded,
        };
        assert_eq!(
            failure_class(&rec("a", 1, false, budget, 0.1)),
            "step_budget"
        );
        assert_eq!(
            failure_class(&rec("a", 1, false, TaskStatus::Succeeded, 0.1)),
            "wrong_result"
        );
        let mut h = rec("a", 1, false, TaskStatus::Succeeded, 0.0);
        h.harness_error = Some("no Chrome".into());
        assert_eq!(failure_class(&h), "harness_error");
    }

    #[test]
    fn the_summary_adds_up() {
        let budget = TaskStatus::Failed {
            reason: FailureKind::StepBudgetExceeded,
        };
        let records = vec![
            rec("a", 1, true, TaskStatus::Succeeded, 0.10),
            rec("b", 1, false, budget.clone(), 0.30),
            rec("a", 2, true, TaskStatus::Succeeded, 0.10),
            rec("b", 2, true, TaskStatus::Succeeded, 0.20),
        ];
        let s = summarize("demo", "default", 2, &records);
        assert_eq!((s.passed, s.total), (3, 4));
        assert_eq!(s.per_run_success, vec![0.5, 1.0]);
        assert!((s.cost_usd - 0.7).abs() < 1e-9);
        assert!((s.cost_per_success_usd.unwrap() - 0.7 / 3.0).abs() < 1e-9);
        assert!((s.cache_read_ratio.unwrap() - 0.8).abs() < 1e-9);
        assert!((s.judge_cost_share.unwrap() - 0.1).abs() < 1e-9);
        assert_eq!(s.recovery_rate, Some(0.5));
        assert_eq!(s.failure_classes["step_budget"], 1);
        assert_eq!((s.loops_detected, s.loops_in_passed_runs), (1, 0));
        assert_eq!(s.mean_steps_passed, Some(6.0));
        assert_eq!(s.tasks[1].id, "b");
        assert_eq!(s.tasks[1].passed, 1);

        let md = markdown(&s, &records);
        assert!(md.contains("3/4 = **75.0%**"), "{md}");
        assert!(md.contains("| step_budget | 1 |"), "{md}");
        assert!(md.contains("Cache read ratio | 80.0%"), "{md}");
        assert!(md.contains("| b | 1 | step_budget |"), "{md}");
    }
}
