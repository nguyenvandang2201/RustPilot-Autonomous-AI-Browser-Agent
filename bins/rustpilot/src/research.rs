//! `rustpilot research`: a question researched by several agents in parallel, answered by a
//! report in which every sentence cites the pages it comes from.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, bail};
use async_trait::async_trait;
use clap::{Args, ValueEnum};
use rp_agent::setup::helper_settings;
use rp_browser::{BrowserPool, PoolConfig, SessionOptions};
use rp_core::{ApprovalAnswer, ApprovalRequest, Approver, TaskId};
use rp_llm::WebSearch;
use rp_memory::{Embedder, HashEmbedder, SemanticStore};
use rp_orchestrator::{
    Allowance, Crew, DomainLimiter, DomainLimits, HttpRobots, JobEnd, JobOutput, Politeness,
    PoolLeaser, ResearchConfig, ResearchOutcome, Supervisor, SupervisorConfig, submit_research,
};
use rp_policy::{PolicyConfig, RulePolicy};
use rp_research::plan::PlanLimits;

use crate::run::{self, Common};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Md,
    Json,
    Csv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EmbedderKind {
    /// Shared words (no model to download).
    Hash,
    /// multilingual-e5-small (build with `--features fastembed`; downloads ~120 MB once).
    E5,
}

#[derive(Debug, Args)]
pub struct ResearchArgs {
    /// The question, in plain language.
    pub question: String,
    /// The most sub-questions, each researched by its own agent at the same time.
    #[arg(long, default_value_t = 4)]
    pub researchers: usize,
    /// Search page with `{q}` for the terms. Default: DuckDuckGo's HTML page.
    #[arg(long, default_value = "https://html.duckduckgo.com/html/?q={q}")]
    pub search_url: String,
    /// Let the model use its own web search (Claude only) to find pages.
    #[arg(long)]
    pub web_search: bool,
    /// Policy profile or file (default: `research`).
    #[arg(long, default_value = "research")]
    pub policy: String,
    /// Cost budget of the whole research (all agents together), in USD.
    #[arg(long)]
    pub max_cost: Option<f64>,
    /// Steps of the whole research.
    #[arg(long, default_value_t = 120)]
    pub max_steps: u32,
    /// Report format on standard output.
    #[arg(long, value_enum, default_value = "md")]
    pub format: Format,
    /// Also write the report here.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Write the report without the reviewer pass.
    #[arg(long)]
    pub no_review: bool,
    /// Folder of the semantic memory of earlier research.
    #[arg(long, default_value = "memory/semantic")]
    pub semantic_dir: PathBuf,
    #[arg(long, value_enum, default_value = "hash")]
    pub embedder: EmbedderKind,
    /// Chrome processes of the pool.
    #[arg(long, default_value_t = 1)]
    pub browsers: usize,
    #[command(flatten)]
    pub common: Common,
}

/// Research agents never get approval for sensitive actions: they only read.
struct ReadOnly;

#[async_trait]
impl Approver for ReadOnly {
    async fn approve(&self, _: &ApprovalRequest) -> ApprovalAnswer {
        ApprovalAnswer::of(false)
    }
}

fn embedder(kind: EmbedderKind, dir: &std::path::Path) -> anyhow::Result<Arc<dyn Embedder>> {
    match kind {
        EmbedderKind::Hash => Ok(Arc::new(HashEmbedder::default())),
        #[cfg(feature = "fastembed")]
        EmbedderKind::E5 => Ok(Arc::new(
            rp_memory::embed::FastEmbedder::multilingual_small(dir.join("models"))?,
        )),
        #[cfg(not(feature = "fastembed"))]
        EmbedderKind::E5 => {
            let _ = dir;
            bail!("this build has no `fastembed` feature: use --embedder hash")
        }
    }
}

/// One research run, as `research` and `eval` set it up.
pub struct Setup<'a> {
    pub question: String,
    pub common: &'a Common,
    pub llm: &'a run::Llm,
    pub policy: PolicyConfig,
    pub policy_name: String,
    pub researchers: usize,
    pub browsers: usize,
    pub search_url: Option<String>,
    pub web_search: bool,
    pub max_cost: f64,
    pub max_steps: u32,
    pub review: bool,
    pub memory: Option<SemanticStore>,
    /// Host names served by the local fixture server (eval): mapped in Chrome, allowed by
    /// the policy and resolved there for robots.txt.
    pub fixture_hosts: Option<(Vec<String>, std::net::SocketAddr)>,
    /// Print findings as they come.
    pub verbose_findings: bool,
}

/// Runs one research and returns what it produced and its run folder.
pub async fn run_once(mut s: Setup<'_>) -> anyhow::Result<(ResearchOutcome, PathBuf)> {
    let (features, mut options) = run::features(s.common, s.llm)?;
    // Research agents do not learn site hints: findings are what they keep.
    options.learn_hints = false;
    if s.web_search {
        options.web_search = Some(WebSearch {
            max_uses: 3,
            ..WebSearch::default()
        });
    }
    let helper = helper_settings(&s.llm.actor);
    let mut chrome = run::chrome(s.common);
    chrome.extra_args = rp_policy::egress::chrome_args(&s.policy.network);
    let mut robots_hosts = Vec::new();
    if let Some((hosts, addr)) = &s.fixture_hosts {
        chrome
            .extra_args
            .push("--host-resolver-rules=MAP *.test 127.0.0.1".into());
        s.policy.network.allow_hosts.extend(hosts.iter().cloned());
        robots_hosts = hosts.iter().map(|h| (h.clone(), *addr)).collect();
    }
    let researchers = s
        .researchers
        .clamp(1, rp_orchestrator::crew::HARD_MAX_FANOUT);
    let browsers = s.browsers.max(1);
    let pool = BrowserPool::start(PoolConfig {
        chrome,
        browsers,
        contexts_per_browser: researchers.div_ceil(browsers),
        ..PoolConfig::default()
    })
    .await?;

    let id = TaskId::new();
    let run_dir = s.common.runs_dir.join(id.to_string());
    let downloads = run_dir.join("downloads");
    std::fs::create_dir_all(&downloads)?;
    let session_policy = s.policy.clone();
    let session_downloads = downloads.clone();
    let options_for_session = move || SessionOptions {
        policy: Arc::new(RulePolicy::new(session_policy.clone())),
        approver: Arc::new(ReadOnly),
        download_dir: session_downloads.clone(),
        features: features.clone(),
    };
    let crew = Crew {
        supervisor: Supervisor::new(SupervisorConfig {
            slots: 1,
            quotas: Default::default(),
        }),
        browsers: Arc::new(PoolLeaser {
            pool: pool.clone(),
            options: Arc::new(options_for_session),
        }),
        llm: Arc::clone(&s.llm.provider),
        actor: s.llm.actor.clone(),
        judge: run::judge(s.common, s.llm),
        options,
        polite: Some(Arc::new(Politeness {
            robots: Some(Arc::new(HttpRobots::new(&robots_hosts)?)),
            limiter: Arc::new(DomainLimiter::new(DomainLimits::default())),
        })),
        observer: None,
        user: "cli".into(),
        policy_profile: s.policy_name.clone(),
        model_profile: s
            .common
            .model_profile
            .clone()
            .unwrap_or_else(|| "default".into()),
        max_fanout: researchers,
        child_cap: Allowance {
            cost_usd: f64::MAX,
            steps: 40,
        },
        child_max_duration: Duration::from_secs(s.policy.budget.max_duration_secs),
    };
    let verbose = s.verbose_findings;
    let cfg = ResearchConfig {
        question: s.question.clone(),
        limits: PlanLimits {
            max_subquestions: researchers,
            ..PlanLimits::default()
        },
        planner: Some(helper.clone()),
        writer: Some(s.llm.actor.clone()),
        reviewer: s.review.then(|| s.llm.judge_settings.clone()),
        extractor: Some(helper),
        search_url: s.search_url.clone(),
        budget: Allowance {
            cost_usd: s.max_cost,
            steps: s.max_steps,
        },
        memory: s.memory.take().map(|m| Arc::new(Mutex::new(m))),
        on_finding: Some(Arc::new(move |_, f| {
            if verbose {
                eprintln!("  + {} ({})", f.claim, f.source_url);
            }
        })),
    };
    let handle = submit_research(&crew, "research", cfg)?;
    let control = Arc::clone(&handle.control);
    let end = tokio::select! {
        e = handle.wait() => Some(e),
        _ = tokio::signal::ctrl_c() => None,
    };
    if end.is_none() {
        eprintln!("Đang huỷ…");
        control.cancel();
    }
    crew.supervisor.shutdown().await;
    pool.shutdown().await;
    let Some(JobEnd::Finished(JobOutput::Research(out))) = end else {
        bail!("the research was cancelled or did not finish");
    };
    for (format, name) in [
        (Format::Md, "report.md"),
        (Format::Json, "report.json"),
        (Format::Csv, "report.csv"),
    ] {
        std::fs::write(run_dir.join(name), render(format, &out))?;
    }
    Ok((*out, run_dir))
}

pub async fn research(args: ResearchArgs) -> anyhow::Result<bool> {
    let policy =
        PolicyConfig::load(&args.policy).with_context(|| format!("policy `{}`", args.policy))?;
    let llm = run::llm(&args.common, None, None)?;
    let memory = SemanticStore::open(
        &args.semantic_dir,
        embedder(args.embedder, &args.semantic_dir)?,
    )
    .with_context(|| format!("semantic memory {}", args.semantic_dir.display()))?;
    let researchers = args
        .researchers
        .clamp(1, rp_orchestrator::crew::HARD_MAX_FANOUT);
    eprintln!("Đang nghiên cứu với tối đa {researchers} agent song song…");
    let max_cost = args
        .max_cost
        .unwrap_or(policy.budget.max_cost_usd * researchers as f64);
    let (out, dir) = run_once(Setup {
        question: args.question.clone(),
        common: &args.common,
        llm: &llm,
        policy,
        policy_name: args.policy.clone(),
        researchers,
        browsers: args.browsers,
        search_url: Some(args.search_url.clone()),
        web_search: args.web_search,
        max_cost,
        max_steps: args.max_steps,
        review: !args.no_review,
        memory: Some(memory),
        fixture_hosts: None,
        verbose_findings: true,
    })
    .await?;
    let text = render(args.format, &out);
    if let Some(path) = &args.out {
        std::fs::write(path, &text).with_context(|| format!("writing {}", path.display()))?;
    }
    println!("{text}");
    let c = &out.citations;
    eprintln!(
        "{} nguồn, {} khẳng định, {} câu; câu không có trích dẫn: {}; URL không truy cập: {}; chi phí ${:.3}. Báo cáo: {}",
        out.report.sources.len(),
        out.report.claims.len(),
        c.total,
        c.uncited,
        c.not_visited.len(),
        out.cost_usd(),
        dir.display()
    );
    Ok(out.citations.ok() && !out.report.sections.is_empty())
}

pub fn render(format: Format, out: &ResearchOutcome) -> String {
    match format {
        Format::Md => rp_research::to_markdown(&out.report),
        Format::Json => {
            serde_json::to_string_pretty(&rp_research::to_json(&out.report)).unwrap_or_default()
        }
        Format::Csv => rp_research::to_csv(&out.report),
    }
}
