//! HTTP API and WebSocket hub (axum) for the web UI.
//!
//! [`Server::start`] opens the store, marks tasks a previous run left unfinished as
//! interrupted, and starts the event writer; [`Server::serve`] answers requests until the
//! shutdown future completes. Routes:
//!
//! - `/api/v1/…`: REST, documented at `/api/docs` (OpenAPI at `/api/openapi.json`);
//! - `/ws`: events, live view, control and takeover (see [`rp_protocol::ClientMsg`]);
//! - everything else: the web UI built by `trunk` (`web_dir`).
//!
//! Every API route but `/health` and `/auth/login` needs a session or an API token (see
//! [`auth`]); every change is limited by role and recorded in the audit log.

mod approvals;
mod audit;
pub mod auth;
mod cluster;
mod error;
mod hub;
mod metrics;
mod openapi;
mod rate;
mod research;
mod routes;
mod runner;
mod security;
pub mod tls;
mod ws;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::Html;
use axum::routing::{delete, get, post};
use rp_core::Secrets;
use rp_protocol::API_PREFIX;
use rp_store::Store;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

pub use audit::csv_line as audit_csv_line;
pub use auth::AuthConfig;
pub use error::ApiError;
pub use research::ResearchSettings;
pub use runner::{BrowserSource, ChromeSource, ConfigLlm, LlmChoice, LlmSource, TaskBrowser};

use crate::approvals::Approvals;
use crate::hub::Hub;
use crate::runner::{Runner, now_ms};

/// Largest request body (a task prompt is at most 20 000 characters).
const MAX_BODY: usize = 64 * 1024;

/// Requests a client may make.
#[derive(Debug, Clone)]
pub struct RateConfig {
    /// API requests a second per client address, on average…
    pub api_per_sec: f64,
    /// …and at once.
    pub api_burst: u32,
    /// Login attempts a minute, per address and per user name.
    pub logins_per_minute: f64,
    pub login_burst: u32,
}

impl Default for RateConfig {
    fn default() -> Self {
        Self {
            api_per_sec: 50.0,
            api_burst: 200,
            logins_per_minute: 10.0,
            login_burst: 10,
        }
    }
}

/// The policy profiles a task may ask for.
pub const POLICY_PROFILES: [&str; 4] = ["default", "strict", "research", "trusted-site"];

#[derive(Clone)]
pub struct ServerConfig {
    /// The database, stored files and traces (`runs/`).
    pub data_dir: PathBuf,
    /// The built web UI (`crates/rp-web/dist`); `None` serves a page saying it is missing.
    pub web_dir: Option<PathBuf>,
    /// Tasks that run at the same time; the others wait in the queue.
    pub max_parallel: usize,
    /// How long an action waits for approval before it counts as refused.
    pub approval_timeout: Duration,
    /// Origins besides the server's own allowed to make changes (a dev server for the UI).
    pub allowed_origins: Vec<String>,
    /// Screenshots older than this are deleted (at start and every six hours); `None` keeps them.
    pub screenshot_retention: Option<Duration>,
    /// Login, sessions and tokens.
    pub auth: AuthConfig,
    pub rate: RateConfig,
    /// The server runs behind a reverse proxy: take the client address from
    /// `X-Forwarded-For`.
    pub trust_proxy: bool,
    /// Policy profiles tasks may use; the first is the default.
    pub policy_profiles: Vec<String>,
    /// Secrets the agent can type without seeing them.
    pub secrets: Option<Arc<dyn Secrets>>,
    /// How research tasks run.
    pub research: ResearchSettings,
    /// Cluster mode: tasks are queued for workers on NATS instead of run here.
    pub cluster: Option<rp_orchestrator::dist::Cluster>,
    /// The database (`postgres://…` or `sqlite://…`); `None`: SQLite in `data_dir`.
    pub database_url: Option<String>,
    /// Where stored files go (S3); `None`: `data_dir/artifacts`.
    pub blobs: Option<Arc<dyn rp_store::Blobs>>,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("data_dir", &self.data_dir)
            .field("web_dir", &self.web_dir)
            .field("max_parallel", &self.max_parallel)
            .field("approval_timeout", &self.approval_timeout)
            .field("allowed_origins", &self.allowed_origins)
            .field("auth", &self.auth)
            .field("rate", &self.rate)
            .field("trust_proxy", &self.trust_proxy)
            .field("policy_profiles", &self.policy_profiles)
            .field("secrets", &self.secrets.is_some())
            .field("research", &self.research)
            .field("cluster", &self.cluster.is_some())
            .field(
                "database",
                &self.database_url.as_ref().map(|u| redact_url(u)),
            )
            .field("blobs", &self.blobs)
            .finish_non_exhaustive()
    }
}

impl ServerConfig {
    #[must_use]
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            web_dir: None,
            max_parallel: 2,
            approval_timeout: Duration::from_secs(300),
            allowed_origins: Vec::new(),
            screenshot_retention: Some(Duration::from_secs(30 * 24 * 3600)),
            auth: AuthConfig::default(),
            rate: RateConfig::default(),
            trust_proxy: false,
            policy_profiles: POLICY_PROFILES.iter().map(|p| (*p).to_owned()).collect(),
            secrets: None,
            research: ResearchSettings::default(),
            cluster: None,
            database_url: None,
            blobs: None,
        }
    }
}

/// A database URL without its password.
#[must_use]
pub fn redact_url(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(scheme), Some(at)) if at > scheme => {
            let user_pass = &url[scheme + 3..at];
            let user = user_pass.split(':').next().unwrap_or("");
            format!("{}{user}:***{}", &url[..scheme + 3], &url[at..])
        }
        _ => url.to_owned(),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error(transparent)]
    Store(#[from] rp_store::StoreError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub config: Arc<ServerConfig>,
    pub store: Store,
    pub hub: Arc<Hub>,
    pub runner: Arc<Runner>,
    pub approvals: Arc<Approvals>,
    pub ws_clients: Arc<AtomicUsize>,
    pub limits: Arc<rate::Limits>,
}

pub struct Server {
    state: AppState,
}

impl Server {
    /// Opens the store in `config.data_dir` and gets ready to run tasks.
    pub async fn start(
        config: ServerConfig,
        llm: Arc<dyn LlmSource>,
        browsers: Arc<dyn BrowserSource>,
    ) -> Result<Self, ServerError> {
        std::fs::create_dir_all(&config.data_dir)?;
        let store = match &config.database_url {
            Some(url) => {
                let blobs: Arc<dyn rp_store::Blobs> = match config.blobs.clone() {
                    Some(b) => b,
                    None => Arc::new(rp_store::LocalBlobs::new(
                        config.data_dir.join("artifacts"),
                    )?),
                };
                Store::connect(url, blobs).await?
            }
            None => Store::open(&config.data_dir).await?,
        };
        if config.cluster.is_none() {
            let interrupted = store
                .fail_unfinished("the server stopped while the task was running", now_ms())
                .await?;
            if !interrupted.is_empty() {
                tracing::warn!(
                    "{} task(s) left unfinished by the last run are marked interrupted",
                    interrupted.len()
                );
            }
        }
        if config.auth.required && store.count_users().await? == 0 {
            tracing::warn!(
                "no user can sign in yet: create one with `rustpilot user add <name> --role admin`"
            );
        }
        {
            // Sessions past their end are removed now and then.
            let store = store.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(3600));
                loop {
                    tick.tick().await;
                    if let Err(e) = store.delete_expired_sessions(now_ms()).await {
                        tracing::warn!("expired sessions: {e}");
                    }
                }
            });
        }
        store
            .audit(now_ms(), "system", "server.started", None, "")
            .await?;
        if let Some(keep) = config.screenshot_retention {
            let store = store.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(6 * 3600));
                loop {
                    tick.tick().await;
                    let keep_ms = u64::try_from(keep.as_millis()).unwrap_or(u64::MAX);
                    match store
                        .delete_screenshots(None, Some(now_ms().saturating_sub(keep_ms)))
                        .await
                    {
                        Ok(0) => {}
                        Ok(n) => {
                            tracing::info!("deleted {n} screenshots past the retention period")
                        }
                        Err(e) => tracing::warn!("screenshot retention: {e}"),
                    }
                }
            });
        }
        let runs_dir = config.data_dir.join("runs");
        let hub = Hub::start(store.clone(), runs_dir.clone());
        let approvals = Arc::new(Approvals::default());
        let config = Arc::new(config);
        let runner = Arc::new(Runner::new(
            store.clone(),
            Arc::clone(&hub),
            Arc::clone(&approvals),
            llm,
            browsers,
            runs_dir,
            Arc::clone(&config),
        ));
        if let Some(cluster) = &config.cluster {
            cluster::start(&runner, cluster);
            let n = runner.reattach(cluster).await?;
            if n > 0 {
                tracing::info!("following {n} task(s) queued or running on the workers");
            }
        }
        let limits = Arc::new(rate::Limits::new(&config.rate));
        Ok(Self {
            state: AppState {
                config,
                store,
                hub,
                runner,
                approvals,
                ws_clients: Arc::new(AtomicUsize::new(0)),
                limits,
            },
        })
    }

    /// Every route, ready for `axum::serve` or a test's `oneshot`.
    pub fn router(&self) -> Router {
        let state = self.state.clone();
        let api = Router::new()
            .route("/tasks", get(routes::list_tasks).post(routes::create_task))
            .route("/tasks/{id}", get(routes::get_task))
            .route("/tasks/{id}/steps", get(routes::get_steps))
            .route("/tasks/{id}/events", get(routes::get_events))
            .route("/tasks/{id}/children", get(routes::get_children))
            .route("/tasks/{id}/findings", get(routes::get_findings))
            .route("/tasks/{id}/report/{format}", get(routes::get_report))
            .route(
                "/tasks/{id}/screenshots",
                axum::routing::delete(routes::delete_screenshots),
            )
            .route("/tasks/{id}/pause", post(routes::pause))
            .route("/tasks/{id}/resume", post(routes::resume))
            .route("/tasks/{id}/cancel", post(routes::cancel))
            .route("/tasks/{id}/approvals", get(routes::list_approvals))
            .route("/tasks/{id}/approvals/{approval_id}", post(routes::decide))
            .route(
                "/tasks/{id}/approvals/{approval_id}/screenshot",
                get(routes::approval_screenshot),
            )
            .route("/approvals", get(routes::inbox))
            .route("/auth/login", post(auth::login))
            .route("/auth/logout", post(auth::logout))
            .route("/auth/me", get(auth::me))
            .route("/tokens", get(auth::list_tokens).post(auth::create_token))
            .route("/tokens/{id}", delete(auth::revoke_token))
            .route("/audit", get(audit::list))
            .route("/audit.csv", get(audit::csv))
            .route(
                "/tasks/{id}/steps/{step}/screenshot",
                get(routes::screenshot),
            )
            .route("/artifacts/{id}", get(routes::artifact))
            .route("/health", get(routes::health))
            .route("/metrics", get(routes::metrics))
            .fallback(|| async { ApiError::NotFound });

        let router = Router::new()
            .nest(API_PREFIX, api)
            .route("/api/openapi.json", get(openapi::spec))
            .route("/api/docs", get(openapi::docs))
            .route("/ws", get(ws::upgrade));
        let router = match self.state.config.web_dir.as_ref() {
            Some(dir) if dir.join("index.html").is_file() => router.fallback_service(
                // Unknown paths are routes of the UI itself.
                ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html"))),
            ),
            _ => router.fallback(|| async { Html(NO_UI) }),
        };
        router
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth::authenticate,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                security::check_origin,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                rate::limit,
            ))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .layer(SetResponseHeaderLayer::if_not_present(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ))
            .layer(SetResponseHeaderLayer::if_not_present(
                header::X_FRAME_OPTIONS,
                HeaderValue::from_static("DENY"),
            ))
            .layer(SetResponseHeaderLayer::if_not_present(
                HeaderName::from_static("referrer-policy"),
                HeaderValue::from_static("no-referrer"),
            ))
            .with_state(state)
    }

    /// Answers on `listener` until `shutdown` completes, then cancels the running tasks
    /// and stores what is left.
    pub async fn serve(
        self,
        listener: tokio::net::TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), ServerError> {
        let app = self
            .router()
            .into_make_service_with_connect_info::<rate::ClientAddr>();
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await?;
        self.shutdown().await;
        Ok(())
    }

    /// As [`serve`](Self::serve), over HTTPS.
    pub async fn serve_tls(
        self,
        listener: tokio::net::TcpListener,
        tls: Arc<tokio_rustls::rustls::ServerConfig>,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), ServerError> {
        let listener = tls::TlsListener::new(listener, tls)?;
        let app = self
            .router()
            .into_make_service_with_connect_info::<rate::ClientAddr>();
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await?;
        self.shutdown().await;
        Ok(())
    }

    /// Cancels the running tasks, waits for their events to be stored and closes the store.
    pub async fn shutdown(&self) {
        self.state.runner.shutdown().await;
        if self.state.config.cluster.is_some() {
            // Workers keep running the tasks; what they send waits in NATS.
            self.state.hub.flush().await;
            self.state.store.close().await;
            return;
        }
        // The runs end within a step once cancelled; give them a moment to record it.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.state.hub.live_tasks() > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.state.hub.flush().await;
        self.state.store.close().await;
    }

    /// The store, for tools and tests.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.state.store
    }
}

const NO_UI: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>RustPilot</title></head>
<body style="font-family: system-ui, sans-serif; max-width: 40rem; margin: 4rem auto">
<h1>RustPilot</h1>
<p>The web UI is not built. Build it with <code>trunk build --release</code> in
<code>crates/rp-web</code>, then start the server with <code>--web-dir crates/rp-web/dist</code>.</p>
<p>The API works without it: see <a href="/api/docs">/api/docs</a>.</p>
</body></html>"#;
