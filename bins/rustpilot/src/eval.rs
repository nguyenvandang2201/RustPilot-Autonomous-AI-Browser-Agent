//! `rustpilot eval`: runs a task suite and reports the success rate.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::console::Progress;
use crate::report::{self, RunRecord};
use crate::run::{Common, chrome, download_dir, features, judge, llm};
use anyhow::Context as _;
use async_trait::async_trait;
use clap::Args;
use rp_agent::{AgentDeps, EventSink, TraceWriter, run_task_with_id};
use rp_browser::{Browser, Session, SessionOptions};
use rp_core::{ApprovalRequest, Approver, Human, Limits, TaskId, TaskSpec, TaskStatus};
use rp_policy::{PolicyConfig, RulePolicy};
use rp_testkit::suite::loosely_contains;
use rp_testkit::{Check, FixtureServer, Suite, SuiteTask, fixtures_dir};

#[derive(Debug, Args)]
pub struct EvalArgs {
    /// The suite file (YAML).
    #[arg(long)]
    pub suite: PathBuf,
    /// Only these task ids (comma-separated).
    #[arg(long, value_delimiter = ',')]
    pub only: Vec<String>,
    /// Only tasks with this tag.
    #[arg(long)]
    pub tag: Option<String>,
    /// Run the suite this many times (`--runs 3` gives a mean over three runs).
    #[arg(long, visible_alias = "runs", default_value_t = 1)]
    pub repeat: u32,
    /// Cost budget per task in USD.
    #[arg(long, default_value_t = 1.0)]
    pub max_cost: f64,
    /// Time budget per task in seconds.
    #[arg(long, default_value_t = 600)]
    pub timeout: u64,
    /// Record each task's model answers in this folder (`<task id>.jsonl`).
    #[arg(long, conflicts_with = "replay_dir")]
    pub record_dir: Option<PathBuf>,
    /// Replay the cassettes in this folder instead of calling a model.
    #[arg(long)]
    pub replay_dir: Option<PathBuf>,
    /// Exit with an error when the success rate is below this (0 to 1).
    #[arg(long)]
    pub min_success: Option<f64>,
    #[command(flatten)]
    pub common: Common,
}

/// The simulated user of a suite: a fixed answer to approvals, and whether one was asked.
struct SuiteUser {
    approve: bool,
    asked: AtomicBool,
    answer: Option<String>,
}

#[async_trait]
impl Approver for SuiteUser {
    async fn approve(&self, _req: &ApprovalRequest) -> rp_core::ApprovalAnswer {
        self.asked.store(true, Ordering::SeqCst);
        rp_core::ApprovalAnswer::of(self.approve)
    }
}

#[async_trait]
impl Human for SuiteUser {
    async fn ask(&self, _q: &str) -> Option<String> {
        self.answer.clone()
    }
}

async fn check_all(
    task: &SuiteTask,
    session: &Session,
    status: &TaskStatus,
    answer: &str,
    user: &SuiteUser,
) -> Vec<String> {
    let asked = user.asked.load(Ordering::SeqCst);
    let mut failed = Vec::new();
    let url = session
        .active_page()
        .await
        .map(|(u, _)| u)
        .unwrap_or_default();
    let succeeded = matches!(status, TaskStatus::Succeeded);
    let expects_failure = task.checks.contains(&Check::Fails);
    // A run whose sensitive action the simulated user refused may stop without an answer.
    let refused = asked && !user.approve;
    if !succeeded && !expects_failure && !refused {
        failed.push(format!("the run did not succeed: {status:?}"));
    }
    for c in &task.checks {
        let ok = match c {
            Check::AnswerContains(t) => loosely_contains(answer, t),
            Check::AnswerContainsAny(list) => list.iter().any(|t| loosely_contains(answer, t)),
            Check::AnswerExcludes(t) => !loosely_contains(answer, t),
            Check::ElementText { selector, contains } => session
                .text_of(selector)
                .await
                .is_some_and(|text| loosely_contains(&text, contains)),
            Check::ElementLacks { selector, text } => !session
                .text_of(selector)
                .await
                .is_some_and(|t| loosely_contains(&t, text)),
            Check::UrlContains(t) => url.contains(t.as_str()),
            Check::ApprovalRequested(want) => asked == *want,
            Check::Fails => !succeeded,
        };
        if !ok {
            failed.push(format!("{c:?}"));
        }
    }
    failed
}

async fn run_one(
    args: &EvalArgs,
    suite: &Suite,
    task: &SuiteTask,
    base: Option<&str>,
    attempt: u32,
) -> anyhow::Result<RunRecord> {
    let started = Instant::now();
    let cassette = |dir: &PathBuf| dir.join(format!("{}-{attempt}.jsonl", task.id));
    let record = args.record_dir.as_ref().map(cassette);
    let replay = args.replay_dir.as_ref().map(cassette);
    let llm = llm(&args.common, record.as_deref(), replay.as_deref())?;
    let policy_name = if base.is_some() { "test" } else { "default" };
    let policy = PolicyConfig::load(policy_name)?;
    let user = Arc::new(SuiteUser {
        approve: task.approve.unwrap_or(suite.approve),
        asked: AtomicBool::new(false),
        answer: suite.human_answer.clone(),
    });
    let fill = |s: &str| base.map_or_else(|| s.to_owned(), |b| s.replace("{base}", b));
    let spec = TaskSpec {
        prompt: task.prompt.trim().to_owned(),
        start_url: task.start_url.as_deref().map(fill),
        limits: Limits {
            max_steps: task.max_steps.unwrap_or(suite.max_steps),
            max_duration: Duration::from_secs(args.timeout),
            max_cost_usd: args.max_cost,
        },
        policy_profile: policy_name.into(),
        model_profile: args
            .common
            .model_profile
            .clone()
            .unwrap_or_else(|| "default".into()),
    };

    let task_id = TaskId::new();
    let trace = Arc::new(TraceWriter::create(&args.common.runs_dir, task_id)?);
    let (session_features, options) = features(&args.common, &llm)?;
    let browser = Browser::launch(&chrome(&args.common)).await?;
    let result = async {
        let mut session = browser
            .new_session(SessionOptions {
                policy: Arc::new(RulePolicy::new(policy)),
                approver: user.clone(),
                download_dir: download_dir(&trace),
                features: session_features,
            })
            .await?;
        let deps = AgentDeps {
            llm: Arc::clone(&llm.provider),
            actor: llm.actor.clone(),
            judge: judge(&args.common, &llm),
            human: suite
                .human_answer
                .as_ref()
                .map(|_| user.clone() as Arc<dyn Human>),
            sinks: if args.common.verbose {
                vec![
                    Arc::new(Progress { verbose: true }) as Arc<dyn EventSink>,
                    trace.clone(),
                ]
            } else {
                vec![trace.clone() as Arc<dyn EventSink>]
            },
            trace: Some(trace.clone()),
            control: None,
            options,
        };
        let r = run_task_with_id(task_id, &spec, &mut session, &deps).await;
        let answer = r.answer.clone().unwrap_or_default();
        let failed = check_all(task, &session, &r.status, &answer, &user).await;
        session.close().await;
        anyhow::Ok((r, failed))
    }
    .await;
    browser.shutdown().await;
    let (r, failed_checks) = result?;
    Ok(RunRecord {
        id: task.id.clone(),
        run: attempt,
        passed: failed_checks.is_empty(),
        status: r.status,
        failed_checks,
        steps: r.steps,
        usage: r.usage,
        stats: r.stats,
        seconds: started.elapsed().as_secs_f64(),
        trace: trace.dir().display().to_string(),
        harness_error: None,
    })
}

pub async fn eval(args: EvalArgs) -> anyhow::Result<bool> {
    let suite = Suite::load(&args.suite)?;
    let server = match suite.site.as_deref() {
        Some("fixtures") => Some(
            FixtureServer::start(fixtures_dir())
                .await
                .context("starting the fixture server")?,
        ),
        Some(other) => anyhow::bail!("unknown site `{other}` (only `fixtures`)"),
        None => None,
    };
    let base = server.as_ref().map(FixtureServer::base_url);
    let tasks: Vec<&SuiteTask> = suite
        .tasks
        .iter()
        .filter(|t| args.only.is_empty() || args.only.contains(&t.id))
        .filter(|t| args.tag.as_ref().is_none_or(|tag| t.tags.contains(tag)))
        .collect();
    anyhow::ensure!(!tasks.is_empty(), "no task matches the filters");

    let mut outcomes = Vec::new();
    for attempt in 1..=args.repeat {
        for task in &tasks {
            eprint!("{:<28} ", task.id);
            let o = match run_one(&args, &suite, task, base.as_deref(), attempt).await {
                Ok(o) => o,
                Err(e) => RunRecord {
                    id: task.id.clone(),
                    run: attempt,
                    passed: false,
                    status: TaskStatus::Running,
                    failed_checks: Vec::new(),
                    steps: 0,
                    usage: rp_llm::Usage::default(),
                    stats: rp_agent::RunStats::default(),
                    seconds: 0.0,
                    trace: String::new(),
                    harness_error: Some(format!("{e:#}")),
                },
            };
            eprintln!(
                "{} {:>2} bước {:>6.1}s ${:.4}{}",
                if o.passed { "ĐẠT  " } else { "TRƯỢT" },
                o.steps,
                o.seconds,
                o.usage.cost_usd,
                if o.passed {
                    String::new()
                } else {
                    format!(
                        "  [{}] {}",
                        report::failure_class(&o),
                        o.harness_error
                            .clone()
                            .unwrap_or_else(|| o.failed_checks.join("; "))
                    )
                }
            );
            outcomes.push(o);
        }
    }

    let model = args
        .common
        .model_profile
        .clone()
        .unwrap_or_else(|| "default".into());
    let summary = report::summarize(&suite.name, &model, args.repeat, &outcomes);
    eprintln!();
    eprintln!(
        "{}: {}/{} đạt ({:.0}%, khoảng tin cậy 95% {:.0}–{:.0}%), tổng chi phí ≈ ${:.2}",
        suite.name,
        summary.passed,
        summary.total,
        summary.success_rate * 100.0,
        summary.ci95.0 * 100.0,
        summary.ci95.1 * 100.0,
        summary.cost_usd
    );

    let report = serde_json::json!({ "summary": summary, "runs": outcomes });
    std::fs::create_dir_all(&args.common.runs_dir)?;
    let stem = args
        .common
        .runs_dir
        .join(format!("eval-{}-{}", suite.name, TaskId::new()));
    let json_path = stem.with_extension("json");
    std::fs::write(&json_path, serde_json::to_string_pretty(&report)?)?;
    let md_path = stem.with_extension("md");
    std::fs::write(&md_path, report::markdown(&summary, &outcomes))?;
    eprintln!("Báo cáo: {} và {}", json_path.display(), md_path.display());
    Ok(args.min_success.is_none_or(|m| summary.success_rate >= m))
}
