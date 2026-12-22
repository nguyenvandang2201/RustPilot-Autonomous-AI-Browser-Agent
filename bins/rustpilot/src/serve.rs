//! `rustpilot serve`: the web UI and its API.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::Args;
use rp_browser::ChromeConfig;
use rp_llm::LlmConfig;
use rp_server::{ChromeSource, ConfigLlm, Server, ServerConfig};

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
    /// Listen on an address other machines can reach. The server has no login yet: anyone
    /// who can reach it can drive your browser.
    #[arg(long)]
    pub allow_remote: bool,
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
}

pub async fn serve(args: ServeArgs) -> anyhow::Result<bool> {
    if !args.bind.ip().is_loopback() {
        if !args.allow_remote {
            bail!(
                "refusing to listen on {}: the server has no login yet, so anyone who can reach \
                 it could drive your browser. Use 127.0.0.1, or pass --allow-remote on a network \
                 you trust.",
                args.bind
            );
        }
        eprintln!(
            "warning: listening on {} without a login; anyone who can reach it can drive the browser",
            args.bind
        );
    }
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
    let chrome = ChromeConfig {
        headful: args.headful,
        no_sandbox: args.no_sandbox,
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
    .with_context(|| format!("opening {}", args.data_dir.display()))?;

    let listener = tokio::net::TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("listening on {}", args.bind))?;
    let addr = listener.local_addr()?;
    eprintln!(
        "RustPilot is ready on http://{addr} (API docs: http://{addr}/api/docs). Ctrl-C stops it."
    );
    server
        .serve(listener, async {
            let _ = tokio::signal::ctrl_c().await;
            eprintln!("stopping: cancelling running tasks…");
        })
        .await?;
    Ok(true)
}
