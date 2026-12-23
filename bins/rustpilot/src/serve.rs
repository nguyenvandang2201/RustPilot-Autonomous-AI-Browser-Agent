//! `rustpilot serve`: the web UI and its API.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::Args;
use rp_browser::ChromeConfig;
use rp_llm::LlmConfig;
use rp_policy::{PolicyConfig, Vault};
use rp_server::{AuthConfig, ChromeSource, ConfigLlm, POLICY_PROFILES, Server, ServerConfig};

use crate::cluster_args::ClusterArgs;

/// Where `trunk build` puts the web UI, relative to the repository.
const DEFAULT_WEB_DIR: &str = "crates/rp-web/dist";

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Address to listen on.
    #[arg(long, default_value = "127.0.0.1:7878")]
    pub bind: SocketAddr,
    /// Database, screenshots and traces.
    #[arg(long, default_value = "rustpilot-data")]
    pub data_dir: PathBuf,
    /// The built web UI (default: crates/rp-web/dist when it exists).
    #[arg(long)]
    pub web_dir: Option<PathBuf>,
    /// Tasks that run at the same time; the others wait.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u16).range(1..=32))]
    pub max_parallel: u16,
    /// Seconds an action waits for approval before it counts as refused.
    #[arg(long, default_value_t = 300)]
    pub approval_timeout: u64,
    /// Another origin allowed to make changes, such as `trunk serve` on http://127.0.0.1:8080.
    #[arg(long)]
    pub allow_origin: Vec<String>,
    /// Listen on an address other machines can reach. Use it with HTTPS (`--tls-cert`) or
    /// behind a reverse proxy that terminates TLS (`--trust-proxy`).
    #[arg(long)]
    pub allow_remote: bool,
    /// No login: every request acts as an admin. Only on 127.0.0.1, for development.
    #[arg(long)]
    pub no_auth: bool,
    /// PEM certificate chain: serve HTTPS (with `--tls-key`).
    #[arg(long, requires = "tls_key")]
    pub tls_cert: Option<PathBuf>,
    /// PEM private key of `--tls-cert`.
    #[arg(long, requires = "tls_cert")]
    pub tls_key: Option<PathBuf>,
    /// Behind a reverse proxy: take client addresses from X-Forwarded-For and mark the
    /// session cookie Secure (the proxy serves HTTPS).
    #[arg(long)]
    pub trust_proxy: bool,
    /// Policy profile of tasks that name none (default, strict, research, trusted-site).
    #[arg(long, default_value = "default")]
    pub policy: String,
    /// Secrets vault the agent may type from (passphrase in RP_VAULT_PASSPHRASE).
    #[arg(long)]
    pub vault: Option<PathBuf>,
    /// LLM configuration file (default: the built-in config/llm.toml).
    #[arg(long)]
    pub llm_config: Option<PathBuf>,
    /// Accept final answers without the judge model.
    #[arg(long)]
    pub no_judge: bool,
    /// Show the browser windows.
    #[arg(long)]
    pub headful: bool,
    /// Start Chrome without its sandbox (needed as root, in containers and on CI).
    #[arg(long, env = "RP_CHROME_NO_SANDBOX", value_parser = clap::builder::FalseyValueParser::new())]
    pub no_sandbox: bool,
    /// Cluster mode: queue tasks on NATS for `rp-worker`s instead of running them here.
    #[command(flatten)]
    pub cluster: ClusterArgs,
    /// The database: `postgres://user@host/db` (password in the URL or PGPASSWORD) or
    /// `sqlite://path`. Default: SQLite in --data-dir.
    #[arg(long, env = "RP_DATABASE_URL", hide_env_values = true)]
    pub database_url: Option<String>,
    /// Keep screenshots and reports in this S3 bucket instead of --data-dir (keys in
    /// RP_S3_ACCESS_KEY and RP_S3_SECRET_KEY).
    #[arg(long, env = "RP_S3_BUCKET")]
    pub s3_bucket: Option<String>,
    /// An S3-compatible server (MinIO…); default: AWS S3 in --s3-region.
    #[arg(long, env = "RP_S3_ENDPOINT", requires = "s3_bucket")]
    pub s3_endpoint: Option<String>,
    #[arg(long, env = "RP_S3_REGION", default_value = "us-east-1")]
    pub s3_region: String,
    /// Put before every object name, e.g. `rustpilot/`.
    #[arg(long, env = "RP_S3_PREFIX", default_value = "")]
    pub s3_prefix: String,
}

/// The S3 bucket of `args`, if one is given.
async fn s3_blobs(args: &ServeArgs) -> anyhow::Result<Option<Arc<dyn rp_store::Blobs>>> {
    let Some(bucket) = args.s3_bucket.clone() else {
        return Ok(None);
    };
    let key = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .with_context(|| format!("--s3-bucket needs {name}"))
    };
    let blobs = rp_store::S3Blobs::new(rp_store::S3Config {
        endpoint: args.s3_endpoint.clone(),
        region: args.s3_region.clone(),
        bucket: bucket.clone(),
        prefix: args.s3_prefix.clone(),
        access_key: key("RP_S3_ACCESS_KEY")?,
        secret_key: key("RP_S3_SECRET_KEY")?,
    })?;
    blobs
        .ensure_bucket()
        .await
        .with_context(|| format!("opening the S3 bucket {bucket}"))?;
    Ok(Some(Arc::new(blobs)))
}

pub async fn serve(args: ServeArgs) -> anyhow::Result<bool> {
    let tls = args.tls_cert.is_some();
    if !args.bind.ip().is_loopback() {
        if args.no_auth {
            bail!(
                "refusing to listen on {} without login: --no-auth is only for 127.0.0.1",
                args.bind
            );
        }
        if !args.allow_remote {
            bail!(
                "refusing to listen on {}: pass --allow-remote to accept connections from other \
                 machines (with --tls-cert/--tls-key, or behind a TLS proxy with --trust-proxy)",
                args.bind
            );
        }
        if !tls && !args.trust_proxy {
            eprintln!(
                "warning: listening on {} over plain HTTP; passwords and session cookies can be \
                 read on the network. Use --tls-cert/--tls-key or a reverse proxy with HTTPS.",
                args.bind
            );
        }
    }
    if !POLICY_PROFILES.contains(&args.policy.as_str()) {
        bail!(
            "unknown policy profile `{}` ({})",
            args.policy,
            POLICY_PROFILES.join(", ")
        );
    }
    let policy = PolicyConfig::load(&args.policy)?;
    let llm_config = LlmConfig::load(args.llm_config.as_deref())?;
    llm_config
        .profile(None)
        .context("the LLM configuration has no default profile")?;
    let web_dir = args.web_dir.clone().or_else(|| {
        let dir = PathBuf::from(DEFAULT_WEB_DIR);
        dir.join("index.html").is_file().then_some(dir)
    });
    if web_dir.is_none() {
        eprintln!(
            "note: the web UI is not built (see crates/rp-web/README.md); the API still works"
        );
    }

    let mut config = ServerConfig::new(args.data_dir.clone());
    config.web_dir = web_dir;
    config.max_parallel = usize::from(args.max_parallel);
    config.approval_timeout = Duration::from_secs(args.approval_timeout);
    config.allowed_origins = args.allow_origin.clone();
    config.auth = if args.no_auth {
        eprintln!("warning: --no-auth: every request acts as an admin");
        AuthConfig::disabled()
    } else {
        AuthConfig {
            secure_cookie: tls || args.trust_proxy,
            ..AuthConfig::default()
        }
    };
    config.trust_proxy = args.trust_proxy;
    // The chosen profile first: it is the default of tasks that name none.
    config.policy_profiles = std::iter::once(args.policy.clone())
        .chain(
            POLICY_PROFILES
                .iter()
                .filter(|p| **p != args.policy)
                .map(|p| (*p).to_owned()),
        )
        .collect();
    if let Some(path) = &args.vault {
        let vault = Vault::open(path, &crate::admin::vault_passphrase()?)
            .with_context(|| format!("opening the vault {}", path.display()))?;
        eprintln!("secrets vault: {} secret(s)", vault.list().len());
        config.secrets = Some(Arc::new(vault));
    }
    config.database_url = args.database_url.clone();
    config.blobs = s3_blobs(&args).await?;
    if let Some(cluster) = args.cluster.config("rustpilot-serve")? {
        let url = cluster.url.clone();
        config.cluster = Some(
            rp_orchestrator::dist::Cluster::connect(&cluster)
                .await
                .with_context(|| format!("connecting to NATS at {url}"))?,
        );
        eprintln!("cluster mode: tasks are queued on {url} for the workers");
    }
    let tls_config = match (&args.tls_cert, &args.tls_key) {
        (Some(cert), Some(key)) => {
            Some(rp_server::tls::load_config(cert, key).map_err(anyhow::Error::msg)?)
        }
        _ => None,
    };
    // One Chrome serves every task: its egress proxy is the default profile's.
    let chrome = ChromeConfig {
        headful: args.headful,
        no_sandbox: args.no_sandbox,
        extra_args: rp_policy::egress::chrome_args(&policy.network),
        ..ChromeConfig::default()
    };
    let server = Server::start(
        config,
        Arc::new(ConfigLlm {
            config: llm_config,
            use_judge: !args.no_judge,
            memory: Some(Arc::new(
                rp_memory::HintStore::open(args.data_dir.join("memory/site-hints.json"))
                    .context("opening the site hints")?,
            )),
        }),
        Arc::new(ChromeSource::new(chrome)),
    )
    .await
    .with_context(|| match &args.database_url {
        Some(url) => format!("opening the database {}", rp_server::redact_url(url)),
        None => format!("opening {}", args.data_dir.display()),
    })?;

    let listener = tokio::net::TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("listening on {}", args.bind))?;
    let addr = listener.local_addr()?;
    let scheme = if tls { "https" } else { "http" };
    eprintln!(
        "RustPilot is ready on {scheme}://{addr} (API docs: {scheme}://{addr}/api/docs). Ctrl-C stops it."
    );
    if !args.no_auth && server.store().count_users().await? == 0 {
        eprintln!(
            "note: nobody can sign in yet. Create an account with \
             `rustpilot user add <name> --role admin --data-dir {}`.",
            args.data_dir.display()
        );
    }
    let clustered = args.cluster.nats_url.is_some();
    let stop = async move {
        crate::cluster_args::stopped().await;
        if clustered {
            eprintln!("stopping: the workers keep running the tasks…");
        } else {
            eprintln!("stopping: cancelling running tasks…");
        }
    };
    match tls_config {
        Some(t) => server.serve_tls(listener, t, stop).await?,
        None => server.serve(listener, stop).await?,
    }
    Ok(true)
}
