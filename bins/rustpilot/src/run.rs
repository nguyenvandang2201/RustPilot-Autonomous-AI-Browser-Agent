//! `rustpilot run`: one task in a fresh browser.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::Args;
use rp_agent::setup::{self, Toggles};
use rp_agent::{
    AcceptAll, AgentDeps, AgentOptions, EventSink, Judge, LlmJudge, TraceWriter, run_task_with_id,
};
use rp_browser::{Browser, ChromeConfig, SessionFeatures, SessionOptions, VisionMode};
use rp_core::{Approver, Human, Limits, TaskId, TaskSpec, TaskStatus};
use rp_llm::{
    LlmConfig, LlmProvider, ModelSettings, ProviderKind, RecordingProvider, ReplayProvider,
};
use rp_memory::HintStore;
use rp_policy::{PolicyConfig, RulePolicy};

use crate::console::{Progress, TerminalApprover, TerminalHuman};

/// Options shared by `run` and `eval`.
#[derive(Debug, Clone, Args)]
pub struct Common {
    /// Model profile from the LLM configuration.
    #[arg(long)]
    pub model_profile: Option<String>,
    /// LLM configuration file (default: the built-in config/llm.toml).
    #[arg(long)]
    pub llm_config: Option<PathBuf>,
    /// Show the browser window.
    #[arg(long)]
    pub headful: bool,
    /// Start Chrome without its sandbox (needed as root, in containers and on CI).
    // `1` and other non-empty values count as true, like everywhere else this variable is read.
    #[arg(long, env = "RP_CHROME_NO_SANDBOX", value_parser = clap::builder::FalseyValueParser::new())]
    pub no_sandbox: bool,
    /// Where run traces go.
    #[arg(long, default_value = "runs")]
    pub runs_dir: PathBuf,
    /// Accept the final answer without the judge model.
    #[arg(long)]
    pub no_judge: bool,
    /// Print the model's thinking summaries.
    #[arg(long, short)]
    pub verbose: bool,
    /// Screenshots: when the model asks (`auto`), after every action (`always`) or never.
    /// Default: `never` for profiles with `vision = false`, else `auto`.
    #[arg(long, value_enum)]
    pub vision: Option<Vision>,
    /// No numbered boxes (Set-of-Mark) on screenshots.
    #[arg(long)]
    pub no_set_of_mark: bool,
    /// No planner: the agent plans by itself with `update_plan`.
    #[arg(long)]
    pub no_plan: bool,
    /// Word matching for `find` instead of a model.
    #[arg(long)]
    pub no_llm_find: bool,
    /// Site hints file.
    #[arg(long, default_value = "memory/site-hints.json")]
    pub memory_file: PathBuf,
    /// Neither read nor learn site hints.
    #[arg(long)]
    pub no_memory: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Vision {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// What to do, in plain language.
    pub task: String,
    /// Open this page before the model starts.
    #[arg(long)]
    pub start_url: Option<String>,
    /// Policy profile (`default`, `strict`, `research`, `trusted-site`, `test`) or a policy
    /// file.
    #[arg(long, default_value = "default")]
    pub policy: String,
    /// Secrets vault the agent may type from (passphrase in RP_VAULT_PASSPHRASE).
    #[arg(long)]
    pub vault: Option<PathBuf>,
    #[arg(long)]
    pub max_steps: Option<u32>,
    /// Time budget in seconds.
    #[arg(long)]
    pub timeout: Option<u64>,
    /// Cost budget in USD.
    #[arg(long)]
    pub max_cost: Option<f64>,
    /// Record the model's answers to this cassette file.
    #[arg(long, conflicts_with = "replay")]
    pub record: Option<PathBuf>,
    /// Replay a cassette instead of calling a model.
    #[arg(long)]
    pub replay: Option<PathBuf>,
    #[command(flatten)]
    pub common: Common,
}

/// The provider and the model settings for a run.
pub struct Llm {
    pub provider: Arc<dyn LlmProvider>,
    pub actor: ModelSettings,
    pub judge_settings: ModelSettings,
    pub kind: ProviderKind,
    /// Whether the model reads images.
    pub vision: bool,
}

/// Session features and agent options from the command line and the model profile.
pub fn features(common: &Common, llm: &Llm) -> anyhow::Result<(SessionFeatures, AgentOptions)> {
    let mut t = Toggles::standard(llm.vision, llm.kind == ProviderKind::Anthropic);
    match common.vision {
        Some(Vision::Auto) => t.vision = VisionMode::Auto,
        Some(Vision::Always) => t.vision = VisionMode::Always,
        Some(Vision::Never) => t.vision = VisionMode::Never,
        None => {}
    }
    t.set_of_mark = !common.no_set_of_mark && t.vision != VisionMode::Never;
    t.planner = !common.no_plan;
    t.llm_find = !common.no_llm_find;
    let memory = if common.no_memory {
        None
    } else {
        Some(Arc::new(
            HintStore::open(&common.memory_file)
                .with_context(|| format!("site hints file {}", common.memory_file.display()))?,
        ))
    };
    Ok(setup::standard(&llm.provider, &llm.actor, t, memory))
}

pub fn llm(common: &Common, record: Option<&Path>, replay: Option<&Path>) -> anyhow::Result<Llm> {
    let config = LlmConfig::load(common.llm_config.as_deref())?;
    let (_, profile) = config.profile(common.model_profile.as_deref())?;
    let provider: Arc<dyn LlmProvider> = match replay {
        Some(path) => Arc::new(ReplayProvider::load(path, false)?),
        None => config.provider(profile)?,
    };
    let provider: Arc<dyn LlmProvider> = match record {
        Some(path) => Arc::new(RecordingProvider::create(provider, path)?),
        None => provider,
    };
    Ok(Llm {
        provider,
        actor: profile.actor.clone(),
        judge_settings: profile.judge.clone(),
        kind: profile.provider,
        vision: profile.vision,
    })
}

pub fn chrome(common: &Common) -> ChromeConfig {
    ChromeConfig {
        headful: common.headful,
        no_sandbox: common.no_sandbox,
        ..ChromeConfig::default()
    }
}

pub fn judge(common: &Common, llm: &Llm) -> Arc<dyn Judge> {
    if common.no_judge {
        Arc::new(AcceptAll)
    } else {
        Arc::new(LlmJudge {
            llm: Arc::clone(&llm.provider),
            settings: llm.judge_settings.clone(),
        })
    }
}

/// A quarantine folder for downloads inside the trace folder.
pub fn download_dir(trace: &TraceWriter) -> PathBuf {
    trace.dir().join("downloads")
}

pub async fn run(args: RunArgs) -> anyhow::Result<bool> {
    let policy_config =
        PolicyConfig::load(&args.policy).with_context(|| format!("policy `{}`", args.policy))?;
    let budget = policy_config.budget.clone();
    let limits = Limits {
        max_steps: args.max_steps.unwrap_or(budget.max_steps),
        max_duration: Duration::from_secs(args.timeout.unwrap_or(budget.max_duration_secs)),
        max_cost_usd: args.max_cost.unwrap_or(budget.max_cost_usd),
    };
    let llm = llm(&args.common, args.record.as_deref(), args.replay.as_deref())?;
    let spec = TaskSpec {
        prompt: args.task.clone(),
        start_url: args.start_url.clone(),
        limits,
        policy_profile: args.policy.clone(),
        model_profile: args
            .common
            .model_profile
            .clone()
            .unwrap_or_else(|| "default".into()),
    };

    let task_id = TaskId::new();
    let trace = Arc::new(
        TraceWriter::create(&args.common.runs_dir, task_id).context("creating the trace folder")?,
    );
    let approver: Arc<dyn Approver> = Arc::new(TerminalApprover::new());
    let human: Arc<dyn Human> = Arc::new(TerminalHuman::new());

    let (mut session_features, options) = features(&args.common, &llm)?;
    if let Some(path) = &args.vault {
        let vault = rp_policy::Vault::open(path, &crate::admin::vault_passphrase()?)
            .with_context(|| format!("opening the vault {}", path.display()))?;
        session_features.secrets = Some(Arc::new(vault));
    }
    let mut chrome_config = chrome(&args.common);
    chrome_config.extra_args = rp_policy::egress::chrome_args(&policy_config.network);
    let browser = Browser::launch(&chrome_config).await?;
    let outcome = async {
        let mut session = browser
            .new_session(SessionOptions {
                policy: Arc::new(RulePolicy::new(policy_config)),
                approver,
                download_dir: download_dir(&trace),
                features: session_features,
            })
            .await?;
        let deps = AgentDeps {
            llm: Arc::clone(&llm.provider),
            actor: llm.actor.clone(),
            judge: judge(&args.common, &llm),
            human: Some(human),
            sinks: vec![
                Arc::new(Progress {
                    verbose: args.common.verbose,
                }) as Arc<dyn EventSink>,
                trace.clone(),
            ],
            trace: Some(trace.clone()),
            control: None,
            options,
        };
        let result = tokio::select! {
            r = run_task_with_id(task_id, &spec, &mut session, &deps) => Some(r),
            _ = tokio::signal::ctrl_c() => None,
        };
        session.close().await;
        anyhow::Ok(result)
    }
    .await;
    // The profile folder is deleted on every path, also after an error or Ctrl-C.
    browser.shutdown().await;

    let Some(result) = outcome? else {
        eprintln!("Đã huỷ (Ctrl-C).");
        bail!("cancelled");
    };
    eprintln!("Trace: {}", trace.dir().display());
    match &result.status {
        TaskStatus::Succeeded => {
            println!("{}", result.answer.unwrap_or_default());
            Ok(true)
        }
        other => {
            if let Some(a) = &result.answer {
                println!("{a}");
            }
            eprintln!("Không hoàn thành: {other:?}");
            Ok(false)
        }
    }
}
