//! `rp-worker`: runs the tasks a RustPilot server in cluster mode (`rustpilot serve --nats …`)
//! queues on NATS, each in its own context of one local Chrome.
//!
//! On SIGTERM it takes no more tasks, lets the running ones finish for `--grace` seconds and
//! hands the rest to other workers, which go on from their checkpoints.

#[path = "../../rustpilot/src/cluster_args.rs"]
mod cluster_args;
mod procs;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::Parser;
use rp_browser::ChromeConfig;
use rp_llm::LlmConfig;
use rp_orchestrator::dist::{CheckpointKey, Cluster, Worker, WorkerConfig};
use rp_orchestrator::runtime::{BrowserSource, ChromeSource, ConfigLlm};
use rp_policy::{PolicyConfig, Vault};
use secrecy::SecretString;

use crate::cluster_args::ClusterArgs;

#[derive(Debug, Parser)]
#[command(
    name = "rp-worker",
    version,
    about = "RustPilot worker for cluster mode"
)]
struct Args {
    #[command(flatten)]
    cluster: ClusterArgs,
    /// This worker's name, unique in the cluster (default: the host name).
    #[arg(long, env = "RP_WORKER_ID")]
    id: Option<String>,
    /// Tasks at once, each with its own browser context.
    #[arg(long, env = "RP_WORKER_SLOTS", default_value_t = 2,
        value_parser = clap::value_parser!(u16).range(1..=32))]
    slots: u16,
    /// Traces of the running tasks (removed when each ends).
    #[arg(long, env = "RP_RUNS_DIR")]
    runs_dir: Option<PathBuf>,
    /// Seconds an action waits for a user's approval before it counts as refused.
    #[arg(long, env = "RP_APPROVAL_TIMEOUT", default_value_t = 300)]
    approval_timeout: u64,
    /// Workers a task may be given to before it is given up.
    #[arg(long, default_value_t = 3)]
    max_attempts: u64,
    /// Seconds the running tasks may take to finish once the worker is asked to stop.
    #[arg(long, env = "RP_DRAIN_GRACE", default_value_t = 120)]
    grace: u64,
    /// `/healthz`, `/readyz` and `/metrics` on this address (for Kubernetes probes).
    #[arg(long, env = "RP_HEALTH_BIND")]
    health_bind: Option<SocketAddr>,
    /// Secrets vault the agent may type from (passphrase in RP_VAULT_PASSPHRASE).
    #[arg(long, env = "RP_VAULT")]
    vault: Option<PathBuf>,
    /// LLM configuration file (default: the built-in config/llm.toml).
    #[arg(long, env = "RP_LLM_CONFIG")]
    llm_config: Option<PathBuf>,
    /// Accept final answers without the judge model.
    #[arg(long)]
    no_judge: bool,
    /// The policy profile whose egress proxy Chrome uses.
    #[arg(long, env = "RP_POLICY", default_value = "default")]
    policy: String,
    /// Show the browser windows.
    #[arg(long)]
    headful: bool,
    /// Start Chrome without its sandbox (needed as root, in containers and on CI).
    #[arg(long, env = "RP_CHROME_NO_SANDBOX", value_parser = clap::builder::FalseyValueParser::new())]
    no_sandbox: bool,
}

fn main() -> ExitCode {
    // The DevTools messages carry typed secrets and page contents.
    let telemetry = rp_telemetry::init("rp-worker", "info", &rp_browser::QUIET_CDP_LOGS);
    rp_orchestrator::dist::trace_context::install(
        Box::new(rp_telemetry::traceparent),
        Box::new(rp_telemetry::adopt),
    );
    if telemetry.exporting() {
        tracing::info!("traces go to the OTLP endpoint");
    }
    let args = Args::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// The checkpoint key from RP_CHECKPOINT_KEY (32 bytes in base64), if set.
fn checkpoint_key() -> anyhow::Result<Option<CheckpointKey>> {
    match std::env::var("RP_CHECKPOINT_KEY") {
        Ok(k) if !k.trim().is_empty() => Ok(Some(
            CheckpointKey::from_base64(k.trim()).context("RP_CHECKPOINT_KEY")?,
        )),
        _ => Ok(None),
    }
}

async fn run(args: Args) -> anyhow::Result<()> {
    let Some(cluster_config) = args.cluster.config("rp-worker")? else {
        bail!("give the NATS servers with --nats or RP_NATS_URL");
    };
    let id = args
        .id
        .clone()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("worker-{}", std::process::id()));
    let key = checkpoint_key()?;
    if key.is_none() {
        tracing::warn!(
            "RP_CHECKPOINT_KEY is not set: checkpoints (conversations, cookies) are stored in \
             NATS unencrypted"
        );
    }
    let policy = PolicyConfig::load(&args.policy)?;
    let llm_config = LlmConfig::load(args.llm_config.as_deref())?;
    llm_config
        .profile(None)
        .context("the LLM configuration has no default profile")?;
    let secrets = match &args.vault {
        Some(path) => {
            let passphrase = match std::env::var("RP_VAULT_PASSPHRASE") {
                Ok(p) if !p.is_empty() => SecretString::from(p),
                _ => bail!("set RP_VAULT_PASSPHRASE to open the vault"),
            };
            let vault = Vault::open(path, &passphrase)
                .with_context(|| format!("opening the vault {}", path.display()))?;
            tracing::info!("secrets vault: {} secret(s)", vault.list().len());
            Some(Arc::new(vault) as Arc<dyn rp_core::Secrets>)
        }
        None => None,
    };
    let runs_dir = args
        .runs_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("rp-worker").join(&id));
    std::fs::create_dir_all(&runs_dir)
        .with_context(|| format!("creating {}", runs_dir.display()))?;

    let url = cluster_config.url.clone();
    let cluster = Cluster::connect(&cluster_config)
        .await
        .with_context(|| format!("connecting to NATS at {url}"))?;
    let chrome = ChromeConfig {
        headful: args.headful,
        no_sandbox: args.no_sandbox,
        extra_args: rp_policy::egress::chrome_args(&policy.network),
        ..ChromeConfig::default()
    };
    let browsers = Arc::new(ChromeSource::new(chrome));
    let worker = Worker::new(
        cluster,
        Arc::new(ConfigLlm {
            config: llm_config,
            use_judge: !args.no_judge,
            // Site hints live with the server; a worker keeps none.
            memory: None,
        }),
        Arc::clone(&browsers) as Arc<dyn BrowserSource>,
        WorkerConfig {
            id: id.clone(),
            slots: usize::from(args.slots),
            runs_dir,
            approval_timeout: Duration::from_secs(args.approval_timeout),
            max_attempts: args.max_attempts.max(1),
            checkpoint_key: key,
            secrets,
            version: env!("CARGO_PKG_VERSION").into(),
        },
    );
    if let Some(addr) = args.health_bind {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("listening on {addr}"))?;
        tokio::spawn(health(listener, Arc::clone(&worker)));
    }
    tracing::info!(worker = %id, "connected to {url}; waiting for tasks");
    let grace = Duration::from_secs(args.grace);
    worker
        .run(
            async move {
                cluster_args::stopped().await;
                tracing::info!(
                    "stopping: no new tasks; the running ones have {}s to finish",
                    grace.as_secs()
                );
            },
            grace,
        )
        .await?;
    browsers.shutdown().await;
    Ok(())
}

/// The probes: alive while the process answers, ready until it drains.
async fn health(listener: tokio::net::TcpListener, worker: Arc<Worker>) {
    use axum::http::StatusCode;
    use axum::routing::get;

    let ready = {
        let w = Arc::clone(&worker);
        move || async move {
            if w.info().draining {
                (StatusCode::SERVICE_UNAVAILABLE, "draining")
            } else {
                (StatusCode::OK, "ready")
            }
        }
    };
    let metrics = move || async move {
        let info = worker.info();
        let procs = tokio::task::spawn_blocking(procs::tree)
            .await
            .ok()
            .flatten();
        let mut out = format!(
            "# HELP rp_worker_slots Tasks this worker can run at once.\n# TYPE rp_worker_slots gauge\nrp_worker_slots {}\n\
             # HELP rp_worker_running Tasks this worker runs now.\n# TYPE rp_worker_running gauge\nrp_worker_running {}\n\
             # HELP rp_worker_draining 1 while the worker stops.\n# TYPE rp_worker_draining gauge\nrp_worker_draining {}\n",
            info.slots,
            info.running.len(),
            u8::from(info.draining)
        );
        out.push_str(&procs::render(procs));
        out
    };
    let app = axum::Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(ready))
        .route("/metrics", get(metrics));
    if let Err(e) = axum::serve(listener, app).await {
        tracing::error!("health endpoint: {e}");
    }
}
