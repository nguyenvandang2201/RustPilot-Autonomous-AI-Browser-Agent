//! A server with a fake browser and a scripted model, for the API and WebSocket tests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use rp_agent::Executor;
use rp_browser::{ApprovalNote, BatchReport, LiveFrame, LiveView, Mark, SessionOptions};
use rp_core::{ApprovalRequest, Approver, RiskLevel, ToolCall, ToolOutcome};
use rp_llm::ModelSettings;
pub use rp_server::AuthConfig;
use rp_server::{BrowserSource, LlmChoice, LlmSource, Server, ServerConfig, TaskBrowser};
use rp_testkit::scripted::{ScriptedProvider, Step, answer, calls, fixed};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use tower::ServiceExt as _;

/// A JPEG small enough to be cheap and real enough to pass as one.
pub const JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0xFF, 0xD9,
];

/// Browsers that answer every call with fixed text after `delay`.
#[derive(Clone)]
pub struct FakeBrowsers {
    pub delay: Duration,
}

pub struct FakeBrowser {
    approver: Arc<dyn Approver>,
    delay: Duration,
    frames: watch::Sender<Option<LiveFrame>>,
    marks: watch::Sender<Option<Mark>>,
    count: u64,
    url: String,
    visited: Vec<String>,
}

/// The text of the pages of the fake web that have any.
pub fn page_text(url: &str) -> Option<&'static str> {
    match url {
        "https://stats.test/lanh" => Some(
            "Niên giám Lanh Hải\nTheo điều tra năm 2025, dân số của thành phố là 2,4 triệu người.",
        ),
        "https://port.test/lanh" => {
            Some("Cảng Lanh Hải\nCảng Lanh Hải đón 14 triệu tấn hàng mỗi năm.")
        }
        _ => None,
    }
}

#[async_trait]
impl BrowserSource for FakeBrowsers {
    async fn open(&self, opts: SessionOptions) -> Result<Box<dyn TaskBrowser>, String> {
        Ok(Box::new(FakeBrowser {
            approver: opts.approver,
            delay: self.delay,
            frames: watch::Sender::new(None),
            marks: watch::Sender::new(None),
            count: 0,
            url: "https://shop.test/".into(),
            visited: Vec::new(),
        }))
    }
}

#[async_trait]
impl Executor for FakeBrowser {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let mut report = BatchReport::default();
        for c in calls {
            self.marks.send_replace(Some(Mark {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 30.0,
                viewport_width: 1280.0,
                viewport_height: 800.0,
            }));
            tokio::time::sleep(self.delay).await;
            self.count += 1;
            self.frames.send_replace(Some(LiveFrame {
                jpeg: Arc::new(JPEG.to_vec()),
                number: self.count,
            }));
            if c.name == "navigate" {
                let url = c.input["url"].as_str().unwrap_or("").to_owned();
                self.url.clone_from(&url);
                self.visited.push(url.clone());
                report
                    .outcomes
                    .push(ToolOutcome::text(c, format!("Navigated to {url}")));
                continue;
            }
            if c.name == "get_page_text"
                && let Some(text) = page_text(&self.url)
            {
                report
                    .outcomes
                    .push(ToolOutcome::text(c, format!("Title: page\n\n{text}")));
                continue;
            }
            if c.name == "left_click" {
                let answer = self
                    .approver
                    .approve(&ApprovalRequest {
                        call_id: c.id.clone(),
                        action: c.name.clone(),
                        summary: "click \"Buy\"".into(),
                        reason: "buying something".into(),
                        risk: RiskLevel::High,
                        page_url: "https://shop.test/".into(),
                        value: None,
                        screenshot: Some(JPEG.to_vec()),
                    })
                    .await;
                let approved = answer.approved;
                // As the real session does: the agent logs the approval from this note.
                report.approvals.push(ApprovalNote {
                    call_id: c.id.clone(),
                    reason: "buying something".into(),
                    risk: RiskLevel::High,
                    approved,
                    note: answer.note.clone(),
                    edited: answer.value.is_some(),
                });
                if !approved {
                    report.outcomes.push(ToolOutcome::error(
                        c,
                        "Error: the user refused this action.",
                    ));
                    continue;
                }
            }
            report
                .outcomes
                .push(ToolOutcome::text(c, format!("{} done.", c.name)));
        }
        self.marks.send_replace(None);
        report
    }

    async fn page(&self) -> Option<(String, String)> {
        Some((self.url.clone(), "Shop".into()))
    }

    async fn visited(&self) -> Vec<String> {
        self.visited.clone()
    }

    async fn screenshot(&self) -> Option<Vec<u8>> {
        Some(JPEG.to_vec())
    }

    async fn fingerprint(&self) -> Option<u64> {
        None
    }
}

#[async_trait]
impl TaskBrowser for FakeBrowser {
    async fn live_view(&mut self) -> Option<LiveView> {
        Some(LiveView {
            frames: self.frames.subscribe(),
            marks: self.marks.subscribe(),
        })
    }

    async fn close(self: Box<Self>) {}
}

/// Every task reads the page `steps` times, then answers.
pub struct Scripts {
    pub steps: usize,
    /// Clicks "Buy" (which needs approval) before answering.
    pub click: bool,
}

pub fn script(steps: usize, click: bool) -> Vec<Step> {
    let mut s: Vec<Step> = (0..steps)
        .map(|_| fixed(calls(vec![("read_page", json!({}))])))
        .collect();
    if click {
        s.push(fixed(calls(vec![(
            "left_click",
            json!({"target": {"type": "ref", "ref": "ref_2"}}),
        )])));
    }
    s.push(fixed(answer("The shirt costs 10 EUR.")));
    s
}

impl LlmSource for Scripts {
    fn choose(&self, profile: &str) -> Result<LlmChoice, String> {
        if profile != "default" {
            return Err("unknown profile".into());
        }
        Ok(LlmChoice {
            provider: Arc::new(ScriptedProvider::new(script(self.steps, self.click))),
            actor: ModelSettings {
                model: "scripted".into(),
                effort: None,
                max_tokens: 1000,
                ..Default::default()
            },
            judge: None,
            features: Default::default(),
            options: Default::default(),
        })
    }
}

pub struct TestServer {
    pub server: Server,
    pub app: Router,
}

/// A server without login (every request acts as a local admin).
pub async fn start(
    dir: &Path,
    steps: usize,
    click: bool,
    delay_ms: u64,
    parallel: usize,
) -> TestServer {
    start_with(dir, steps, click, delay_ms, parallel, |c| {
        c.auth = AuthConfig::disabled();
    })
    .await
}

pub async fn start_with(
    dir: &Path,
    steps: usize,
    click: bool,
    delay_ms: u64,
    parallel: usize,
    adjust: impl FnOnce(&mut ServerConfig),
) -> TestServer {
    let mut config = ServerConfig::new(dir.to_path_buf());
    config.max_parallel = parallel;
    config.approval_timeout = Duration::from_secs(30);
    config.policy_profiles.push("test".into());
    adjust(&mut config);
    let server = Server::start(
        config,
        Arc::new(Scripts { steps, click }),
        Arc::new(FakeBrowsers {
            delay: Duration::from_millis(delay_ms),
        }),
    )
    .await
    .unwrap();
    let app = server.router();
    TestServer { server, app }
}

/// A request through the router, without a socket.
pub async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

pub async fn create(app: &Router, prompt: &str) -> String {
    let (status, task) = call(
        app,
        Method::POST,
        "/api/v1/tasks",
        Some(json!({ "prompt": prompt, "start_url": "https://shop.test/" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    task["id"].as_str().unwrap().to_owned()
}

/// Polls a task until `done` holds for it.
pub async fn wait_for(app: &Router, id: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let (status, task) = call(app, Method::GET, &format!("/api/v1/tasks/{id}"), None).await;
        assert_eq!(status, StatusCode::OK);
        if done(&task) {
            return task;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}: {task}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub async fn wait_state(app: &Router, id: &str, state: &str) -> Value {
    wait_for(app, id, state, |t| t["state"] == state).await
}

/// The server on a real socket, for WebSocket clients.
pub struct Listening {
    pub addr: SocketAddr,
    pub app: Router,
    stop: Option<oneshot::Sender<()>>,
    done: Option<tokio::task::JoinHandle<()>>,
}

impl Listening {
    pub fn ws_url(&self) -> String {
        format!("ws://{}/ws", self.addr)
    }

    /// Stops the server gracefully (running tasks are cancelled, events stored).
    pub async fn stop(mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(d) = self.done.take() {
            d.await.unwrap();
        }
    }
}

pub async fn listen(t: TestServer) -> Listening {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let app = t.app.clone();
    let done = tokio::spawn(async move {
        t.server
            .serve(listener, async move {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    Listening {
        addr,
        app,
        stop: Some(stop),
        done: Some(done),
    }
}

/// A folder removed when dropped.
pub struct TempDir(pub std::path::PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let p = std::env::temp_dir().join(format!("rp-server-test-{}", rp_core::TaskId::new()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
