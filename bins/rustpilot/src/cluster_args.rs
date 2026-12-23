//! Options of cluster mode shared by `rustpilot serve` and `rp-worker` (which includes this
//! file): how to reach NATS.

use std::path::PathBuf;

use anyhow::Context as _;
use clap::Args;
use rp_orchestrator::dist::ClusterConfig;

#[derive(Debug, Clone, Args)]
pub struct ClusterArgs {
    /// NATS servers (`nats://host:4222`, `tls://…`, several separated by commas).
    #[arg(long = "nats", env = "RP_NATS_URL")]
    pub nats_url: Option<String>,
    /// A NATS credentials file (user JWT and NKey seed).
    #[arg(long, env = "RP_NATS_CREDS")]
    pub nats_creds: Option<PathBuf>,
    /// A file holding an NKey seed (when there is no credentials file).
    #[arg(long, env = "RP_NATS_NKEY_FILE", conflicts_with = "nats_creds")]
    pub nats_nkey_file: Option<PathBuf>,
    /// The CA of the NATS servers' certificates: TLS is then required.
    #[arg(long, env = "RP_NATS_CA")]
    pub nats_ca: Option<PathBuf>,
    /// A client certificate for mutual TLS (with `--nats-key`).
    #[arg(long, env = "RP_NATS_CERT", requires = "nats_key")]
    pub nats_cert: Option<PathBuf>,
    #[arg(long, env = "RP_NATS_KEY", requires = "nats_cert")]
    pub nats_key: Option<PathBuf>,
    /// Keeps this deployment apart from others on the same NATS (a-z, 0-9 and _).
    #[arg(long, env = "RP_NAMESPACE", default_value = "")]
    pub namespace: String,
    /// Copies of each stream and bucket: 1 on a single NATS server, 3 in a NATS cluster.
    #[arg(long, env = "RP_NATS_REPLICAS", default_value_t = 1)]
    pub nats_replicas: usize,
}

impl ClusterArgs {
    /// `None` when no NATS URL is given.
    pub fn config(&self, name: &str) -> anyhow::Result<Option<ClusterConfig>> {
        let Some(url) = self.nats_url.clone().filter(|u| !u.trim().is_empty()) else {
            return Ok(None);
        };
        let nkey_seed = match &self.nats_nkey_file {
            Some(p) => Some(
                std::fs::read_to_string(p)
                    .with_context(|| format!("reading the NKey seed {}", p.display()))?
                    .trim()
                    .to_owned(),
            ),
            None => None,
        };
        Ok(Some(ClusterConfig {
            url,
            creds_file: self.nats_creds.clone(),
            nkey_seed,
            ca_file: self.nats_ca.clone(),
            client_cert: self.nats_cert.clone().zip(self.nats_key.clone()),
            name: name.to_owned(),
            replicas: self.nats_replicas.max(1),
            namespace: self.namespace.clone(),
        }))
    }
}

/// Resolves on Ctrl-C, or on SIGTERM (what Kubernetes and Docker send).
pub async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
