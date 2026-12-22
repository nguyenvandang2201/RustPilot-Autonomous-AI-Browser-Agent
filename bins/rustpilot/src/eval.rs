//! `rustpilot eval`: runs a task suite and reports the success rate.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use async_trait::async_trait;
use clap::Args;
use rp_agent::{AgentDeps, EventSink, TraceWriter, run_task_with_id};
use rp_browser::{Browser, Session, SessionOptions};
use rp_core::{ApprovalRequest, Approver, Human, Limits, TaskId, TaskSpec, TaskStatus};
use rp_policy::{PolicyConfig, RulePolicy};
use rp_testkit::suite::loosely_contains;
use rp_testkit::{Check, FixtureServer, Suite, SuiteTask, fixtures_dir};
use serde_json::json;

use crate::console::Progress;
use crate::run::{Common, chrome, download_dir, judge, llm};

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
    /// Run every task this many times.
    #[arg(long, default_value_t = 1)]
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
    async fn approve(&self, _req: &ApprovalRequest) -> bool {
        self.asked.store(true, Ordering::SeqCst);
        self.approve
    }
}

#[async_trait]
impl Human for SuiteUser {
    async fn ask(&self, _q: &str) -> Option<String> {
        self.answer.clone()
    }
}

struct Outcome {
    id: String,
    passed: bool,
    status: TaskStatus,
    failed_checks: Vec<String>,
    steps: u32,
    cost: f64,
    secs: f64,
    trace: PathBuf,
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
) -> anyhow::Result<Outcome> {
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
    let browser = Browser::launch(&chrome(&args.common)).await?;
    let result = async {
        let mut session = browser
            .new_session(SessionOptions {
                policy: Arc::new(RulePolicy::new(policy)),
                approver: user.clone(),
                download_dir: download_dir(&trace),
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
    Ok(Outcome {
        id: task.id.clone(),
        passed: failed_checks.is_empty(),
        status: r.status,
        failed_checks,
        steps: r.steps,
        cost: r.usage.cost_usd,
        secs: started.elapsed().as_secs_f64(),
        trace: trace.dir().to_owned(),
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
                Err(e) => Outcome {
                    id: task.id.clone(),
                    passed: false,
                    status: TaskStatus::Failed {
                        reason: rp_core::FailureKind::LlmError {
                            detail: format!("{e:#}"),
                        },
                    },
                    failed_checks: vec![format!("harness error: {e:#}")],
                    steps: 0,
                    cost: 0.0,
                    secs: 0.0,
                    trace: PathBuf::new(),
                },
            };
            eprintln!(
                "{} {:>2} bước {:>6.1}s ${:.4}{}",
                if o.passed { "ĐẠT  " } else { "TRƯỢT" },
                o.steps,
                o.secs,
                o.cost,
                if o.passed {
                    String::new()
                } else {
                    format!("  {}", o.failed_checks.join("; "))
                }
            );
            outcomes.push(o);
        }
    }

    let passed = outcomes.iter().filter(|o| o.passed).count();
    let rate = passed as f64 / outcomes.len() as f64;
    let cost: f64 = outcomes.iter().map(|o| o.cost).sum();
    eprintln!();
    eprintln!(
        "{}: {passed}/{} đạt ({:.0}%), tổng chi phí ≈ ${cost:.2}",
        suite.name,
        outcomes.len(),
        rate * 100.0
    );

    let report = json!({
        "suite": suite.name,
        "passed": passed,
        "total": outcomes.len(),
        "success_rate": rate,
        "cost_usd": cost,
        "tasks": outcomes.iter().map(|o| json!({
            "id": o.id, "passed": o.passed, "status": o.status, "failed_checks": o.failed_checks,
            "steps": o.steps, "cost_usd": o.cost, "seconds": o.secs, "trace": o.trace,
        })).collect::<Vec<_>>(),
    });
    std::fs::create_dir_all(&args.common.runs_dir)?;
    let path = args
        .common
        .runs_dir
        .join(format!("eval-{}-{}.json", suite.name, TaskId::new()));
    std::fs::write(&path, serde_json::to_string_pretty(&report)?)?;
    eprintln!("Báo cáo: {}", path.display());
    Ok(args.min_success.is_none_or(|m| rate >= m))
}
