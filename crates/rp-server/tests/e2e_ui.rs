//! The web UI end to end: the server runs tasks in a real Chrome with a scripted model,
//! and a second Chrome (driven by `rp-browser`, the agent's own browser layer) uses the UI
//! as a person would. Needs Chrome and the built UI:
//!
//! ```sh
//! (cd crates/rp-web && trunk build --release)
//! RP_CHROME_PATH=/path/to/chrome RP_CHROME_NO_SANDBOX=1 \
//!   cargo nextest run -p rp-server --test e2e_ui --run-ignored only
//! ```
//!
//! `RP_WEB_DIST` points to another build of the UI; with `RP_UI_SHOTS=<folder>` the test
//! saves screenshots of the pages it visits there.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::Method;
use common::{TempDir, TestServer, call, listen, wait_state};
use futures::{SinkExt as _, StreamExt as _};
use rp_browser::{Browser, ChromeConfig, Session, SessionOptions};
use rp_core::{ApprovalRequest, Approver, ToolCall};
use rp_llm::ModelSettings;
use rp_policy::{PolicyConfig, RulePolicy};
use rp_protocol::Role;
use rp_server::{AuthConfig, ChromeSource, LlmChoice, LlmSource, Server, ServerConfig};
use rp_testkit::scripted::{ScriptedProvider, Step, answer, calls, find_ref, fixed, step};
use rp_testkit::{FixtureServer, fixtures_dir};
use serde_json::{Value, json};

/// Each new task gets the next script.
struct Scripts(Mutex<VecDeque<Vec<Step>>>);

impl LlmSource for Scripts {
    fn choose(&self, _profile: &str) -> Result<LlmChoice, String> {
        let steps = self.0.lock().unwrap().pop_front().ok_or("no script left")?;
        Ok(LlmChoice {
            provider: Arc::new(ScriptedProvider::new(steps)),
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

/// The person's own browser: what they do there is up to them.
struct Allow;

#[async_trait::async_trait]
impl Approver for Allow {
    async fn approve(&self, _: &ApprovalRequest) -> rp_core::ApprovalAnswer {
        rp_core::ApprovalAnswer::yes()
    }
}

fn chrome() -> ChromeConfig {
    ChromeConfig {
        no_sandbox: std::env::var_os("RP_CHROME_NO_SANDBOX").is_some(),
        ..ChromeConfig::default()
    }
}

fn web_dist() -> PathBuf {
    let dir = std::env::var_os("RP_WEB_DIST").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../rp-web/dist"),
        PathBuf::from,
    );
    assert!(
        dir.join("index.html").is_file(),
        "the UI is not built: run `trunk build --release` in crates/rp-web (or set RP_WEB_DIST)"
    );
    dir
}

async fn server(data: &std::path::Path, scripts: Vec<Vec<Step>>) -> TestServer {
    server_with(data, scripts, 2, Some(web_dist())).await
}

async fn server_with(
    data: &std::path::Path,
    scripts: Vec<Vec<Step>>,
    parallel: usize,
    web_dir: Option<PathBuf>,
) -> TestServer {
    server_auth(data, scripts, parallel, web_dir, AuthConfig::disabled()).await
}

async fn server_auth(
    data: &std::path::Path,
    scripts: Vec<Vec<Step>>,
    parallel: usize,
    web_dir: Option<PathBuf>,
    auth: AuthConfig,
) -> TestServer {
    let mut config = ServerConfig::new(data.to_path_buf());
    config.web_dir = web_dir;
    config.max_parallel = parallel;
    config.auth = auth;
    config.policy_profiles.push("test".into());
    let server = Server::start(
        config,
        Arc::new(Scripts(Mutex::new(scripts.into()))),
        Arc::new(ChromeSource::new(chrome())),
    )
    .await
    .unwrap();
    let app = server.router();
    TestServer { server, app }
}

/// The person's browser.
struct Viewer {
    browser: Option<Browser>,
    session: Option<Session>,
    next: u32,
}

impl Viewer {
    async fn open(dir: &std::path::Path) -> Self {
        let browser = Browser::launch(&chrome()).await.unwrap();
        let session = browser
            .new_session(SessionOptions {
                policy: Arc::new(RulePolicy::new(PolicyConfig::load("test").unwrap())),
                approver: Arc::new(Allow),
                download_dir: dir.join("viewer-downloads"),
                features: Default::default(),
            })
            .await
            .unwrap();
        Self {
            browser: Some(browser),
            session: Some(session),
            next: 0,
        }
    }

    fn session(&mut self) -> &mut Session {
        self.session.as_mut().unwrap()
    }

    async fn run(&mut self, name: &str, input: Value) -> String {
        self.next += 1;
        let call = ToolCall {
            id: format!("toolu_v{}", self.next),
            name: name.to_owned(),
            input: input.clone(),
            toolset: Some("browser".to_owned()),
        };
        let mut approvals = Vec::new();
        let out = self.session().execute(&call, &mut approvals).await;
        assert!(!out.is_error, "{name} {input}: {}", out.joined_text());
        out.joined_text()
    }

    async fn goto(&mut self, url: &str) {
        self.run("navigate", json!({ "url": url })).await;
    }

    /// Waits until `selector` matches and its text satisfies `ok`.
    async fn wait_text(&mut self, selector: &str, what: &str, ok: impl Fn(&str) -> bool) -> String {
        let start = Instant::now();
        loop {
            if let Some(t) = self.session().text_of(selector).await
                && ok(&t)
            {
                return t;
            }
            if start.elapsed() > Duration::from_secs(30) {
                self.shot("timeout").await;
                panic!(
                    "timed out waiting for {what} ({selector}): {:?}; the page: {:?}",
                    self.session().text_of(selector).await,
                    self.session().text_of("main").await
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Saves a screenshot as `<RP_UI_SHOTS>/<name>.jpg` when that variable is set.
    async fn shot(&mut self, name: &str) {
        let Some(dir) = std::env::var_os("RP_UI_SHOTS") else {
            return;
        };
        if let Some(jpeg) = self.session().trace_screenshot().await {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(PathBuf::from(dir).join(format!("{name}.jpg")), jpeg).unwrap();
        }
    }

    async fn close(mut self) {
        if let Some(s) = self.session.take() {
            s.close().await;
        }
        if let Some(b) = self.browser.take() {
            b.shutdown().await;
        }
    }
}

fn wait_a_moment() -> Step {
    fixed(calls(vec![("wait", json!({ "duration": 1.0 }))]))
}

/// Seconds the slow task waits before it finds what it looks for.
const WAITS: usize = 10;
/// Its steps: the waits, `find`, one more wait, the answer.
const SLOW_STEPS: usize = WAITS + 3;

fn slow_task() -> Vec<Step> {
    let mut steps: Vec<Step> = (0..WAITS).map(|_| wait_a_moment()).collect();
    steps.push(fixed(calls(vec![(
        "find",
        json!({ "query": "Mũ lưỡi trai" }),
    )])));
    steps.push(wait_a_moment());
    steps.push(fixed(answer("Mũ lưỡi trai có trong cửa hàng.")));
    steps
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH) and the built UI (trunk build)"]
async fn the_ui_creates_follows_and_replays_tasks() {
    let dir = TempDir::new();
    let site = FixtureServer::start(fixtures_dir()).await.unwrap();
    let scripts = vec![
        // Created from the form: it answers at once.
        vec![fixed(answer("Xin chào từ RustPilot."))],
        // Created through the API on a fixture page: slow enough to watch live (opening a
        // page that streams can take the viewer a few seconds).
        slow_task(),
    ];
    let s = listen(server(dir.path(), scripts).await).await;
    let base = format!("http://{}", s.addr);
    let mut viewer = Viewer::open(dir.path()).await;

    // 1. A task from the New task form.
    viewer.goto(&format!("{base}/new")).await;
    viewer
        .wait_text("button[type=submit]", "the form", |t| t == "Start")
        .await;
    viewer.shot("1-new-task").await;
    let form = viewer
        .run("read_page", json!({ "filter": "interactive" }))
        .await;
    let prompt = find_ref(&form, "textbox \"What should the agent do?\"")
        .unwrap_or_else(|| panic!("no prompt box in {form}"));
    viewer
        .run(
            "form_input",
            json!({ "target": { "type": "ref", "ref": prompt }, "value": "Nói xin chào." }),
        )
        .await;
    let start = find_ref(&form, "button \"Start\"").unwrap();
    viewer
        .run(
            "left_click",
            json!({ "target": { "type": "ref", "ref": start } }),
        )
        .await;
    let answer_box = viewer
        .wait_text(".result.ok", "the answer", |t| {
            t.contains("Xin chào từ RustPilot.")
        })
        .await;
    assert!(answer_box.starts_with("Answer"), "{answer_box}");
    let (url, _) = viewer.session().active_page().await.unwrap();
    assert!(
        url.contains("/tasks/"),
        "the form opened the task's page: {url}"
    );
    viewer.shot("2-answered").await;

    // 2. A running task: the live view shows pictures from the agent's browser.
    let (_, task) = call(
        &s.app,
        Method::POST,
        "/api/v1/tasks",
        Some(json!({
            "prompt": "Tìm mũ lưỡi trai.",
            "start_url": site.url("shop/index.html"),
            "policy_profile": "test",
        })),
    )
    .await;
    let id = task["id"].as_str().unwrap().to_owned();
    // The socket itself sends pictures of the real browser.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", s.addr))
        .await
        .unwrap();
    let sub = json!({ "type": "subscribe", "task_id": id, "after_seq": 0 }).to_string();
    ws.send(tokio_tungstenite::tungstenite::Message::Text(sub.into()))
        .await
        .unwrap();
    let started = Instant::now();
    let picture = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(Ok(m)) = ws.next().await {
            if let tokio_tungstenite::tungstenite::Message::Binary(b) = m {
                return Some(b.len());
            }
        }
        None
    })
    .await;
    println!(
        "first picture over the socket after {:?}: {picture:?}",
        started.elapsed()
    );
    assert!(
        matches!(picture, Ok(Some(n)) if n > 16),
        "no picture over the socket"
    );
    drop(ws);
    viewer.goto(&format!("{base}/tasks/{id}")).await;
    viewer
        .wait_text(".frame img[src^='blob:']", "a live picture", |_| true)
        .await;
    viewer
        .wait_text(".badge", "the running state", |t| t == "Running")
        .await;
    viewer
        .wait_text(".timeline", "a step", |t| t.contains("Step 2"))
        .await;
    viewer.shot("3-live").await;
    let timeline = viewer
        .wait_text(".timeline", "the search", |t| t.contains("find"))
        .await;
    assert!(timeline.contains("Step 1"), "{timeline}");
    viewer
        .wait_text(".result.ok", "the answer", |t| {
            t.contains("Mũ lưỡi trai có trong cửa hàng.")
        })
        .await;
    wait_state(&s.app, &id, "succeeded").await;

    // 3. Opened again, the page shows the whole timeline and the stored pictures.
    viewer.goto(&format!("{base}/tasks/{id}")).await;
    let timeline = viewer
        .wait_text(".timeline", "the replayed timeline", |t| {
            t.contains(&format!("Step {SLOW_STEPS}"))
        })
        .await;
    for n in 1..=SLOW_STEPS {
        assert!(
            timeline.contains(&format!("Step {n}")),
            "step {n} in {timeline}"
        );
    }
    viewer
        .wait_text(".frame img[src*='/screenshot']", "a stored picture", |_| {
            true
        })
        .await;
    viewer.shot("4-replay").await;

    // 4. After a restart the history is still there.
    s.stop().await;
    let s = listen(server(dir.path(), Vec::new()).await).await;
    let base = format!("http://{}", s.addr);
    viewer.goto(&format!("{base}/tasks/{id}")).await;
    let timeline = viewer
        .wait_text(".timeline", "the timeline after a restart", |t| {
            t.contains(&format!("Step {SLOW_STEPS}"))
        })
        .await;
    assert!(timeline.contains("Step 1"));
    viewer
        .wait_text(".frame img[src*='/screenshot']", "a stored picture", |_| {
            true
        })
        .await;
    viewer.goto(&format!("{base}/history")).await;
    viewer
        .wait_text(".task-list", "both tasks in the history", |t| {
            t.contains("Tìm mũ lưỡi trai.") && t.contains("Nói xin chào.")
        })
        .await;
    viewer.shot("5-history").await;
    viewer.goto(&base).await;
    viewer
        .wait_text(".task-list", "the dashboard", |t| {
            t.contains("Nói xin chào.")
        })
        .await;
    viewer.shot("6-dashboard").await;

    viewer.close().await;
    s.stop().await;
}

/// Five tasks at once share one Chrome, each in its own context with its own live view.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn five_tasks_run_at_once_in_one_chrome_each_with_its_own_live_view() {
    let dir = TempDir::new();
    let site = FixtureServer::start(fixtures_dir()).await.unwrap();
    let pages = [
        "shop/index.html",
        "lab/index.html",
        "forms/index.html",
        "tables/index.html",
        "lab/animation.html",
    ];
    let scripts = pages
        .iter()
        .map(|_| {
            let mut s: Vec<Step> = (0..4).map(|_| wait_a_moment()).collect();
            s.push(fixed(answer("Xong.")));
            s
        })
        .collect();
    let s = listen(server_with(dir.path(), scripts, 5, None).await).await;
    let mut ids = Vec::new();
    for page in pages {
        let (status, task) = call(
            &s.app,
            Method::POST,
            "/api/v1/tasks",
            Some(json!({
                "prompt": format!("Xem {page}."),
                "start_url": site.url(page),
                "policy_profile": "test",
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{task}");
        ids.push(
            task["id"]
                .as_str()
                .unwrap()
                .parse::<rp_core::TaskId>()
                .unwrap(),
        );
    }

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", s.addr))
        .await
        .unwrap();
    for id in &ids {
        let sub = json!({ "type": "subscribe", "task_id": id, "after_seq": 0 }).to_string();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(sub.into()))
            .await
            .unwrap();
    }
    let mut most_running = 0;
    let mut pictures = std::collections::HashMap::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while pictures.len() < ids.len() || most_running < 5 {
        assert!(
            Instant::now() < deadline,
            "pictures from {} of 5 tasks, at most {most_running} running at once",
            pictures.len()
        );
        let (_, health) = call(&s.app, Method::GET, "/api/v1/health", None).await;
        most_running = most_running.max(health["running"].as_u64().unwrap_or(0));
        if let Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(b)))) =
            tokio::time::timeout(Duration::from_millis(200), ws.next()).await
        {
            let (id, jpeg) = rp_protocol::decode_frame(&b).unwrap();
            assert!(ids.contains(&id) && jpeg.starts_with(&[0xFF, 0xD8]));
            *pictures.entry(id).or_insert(0) += 1;
        }
    }
    println!(
        "pictures per task: {:?}",
        pictures.values().collect::<Vec<_>>()
    );
    for id in &ids {
        wait_state(&s.app, &id.to_string(), "succeeded").await;
    }
    s.stop().await;
}

/// A REST call with an API token.
async fn call_as(
    app: &axum::Router,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (axum::http::StatusCode, Value) {
    use tower::ServiceExt as _;
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            axum::body::Body::from(b.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Signs in through the login page, opens a task that needs approval, sees the page with
/// the button outlined, and refuses with a note; the decision is in the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH) and the built UI (trunk build)"]
async fn an_operator_signs_in_and_answers_an_approval() {
    const PASSWORD: &str = "a long enough password";
    let dir = TempDir::new();
    let site = FixtureServer::start(fixtures_dir()).await.unwrap();
    let order = vec![
        fixed(calls(vec![(
            "read_page",
            json!({ "filter": "interactive" }),
        )])),
        step(|v| {
            let r = v.ref_of("button \"Đặt hàng\"").expect("the order button");
            calls(vec![(
                "left_click",
                json!({ "target": { "type": "ref", "ref": r } }),
            )])
        }),
        fixed(answer("Không đặt hàng: người dùng từ chối.")),
    ];
    let t = server_auth(
        dir.path(),
        vec![order],
        2,
        Some(web_dist()),
        AuthConfig::default(),
    )
    .await;
    let store = t.server.store().clone();
    let hash = rp_server::auth::hash_password(PASSWORD).unwrap();
    store
        .create_user("op", &hash, Role::Operator, 0)
        .await
        .unwrap();
    store
        .create_user("boss", &hash, Role::Admin, 0)
        .await
        .unwrap();
    let admin_token = "rpt_test-admin-token";
    store
        .create_token(&rp_store::NewToken {
            id: "t-admin",
            name: "test",
            username: "boss",
            role: Role::Admin,
            token_sha256: &rp_store::sha256_hex(admin_token.as_bytes()),
            created_ms: 0,
        })
        .await
        .unwrap();
    let s = listen(t).await;
    let base = format!("http://{}", s.addr);
    let mut viewer = Viewer::open(dir.path()).await;

    // Signed out, every page is the login form.
    viewer.goto(&format!("{base}/approvals")).await;
    viewer
        .wait_text("button[type=submit]", "the login form", |t| t == "Sign in")
        .await;
    viewer.shot("a1-login").await;
    let form = viewer
        .run("read_page", json!({ "filter": "interactive" }))
        .await;
    let name = find_ref(&form, "textbox \"Name\"").unwrap_or_else(|| panic!("{form}"));
    let password = find_ref(&form, "\"Password\"").unwrap_or_else(|| panic!("{form}"));
    let submit = find_ref(&form, "button \"Sign in\"").unwrap();
    for (r, v) in [(name, "op"), (password, PASSWORD)] {
        viewer
            .run(
                "form_input",
                json!({ "target": { "type": "ref", "ref": r }, "value": v }),
            )
            .await;
    }
    viewer
        .run(
            "left_click",
            json!({ "target": { "type": "ref", "ref": submit } }),
        )
        .await;
    viewer
        .wait_text(".who", "the signed-in user", |t| {
            t.contains("op (operator)")
        })
        .await;

    let (status, task) = call_as(
        &s.app,
        admin_token,
        Method::POST,
        "/api/v1/tasks",
        Some(json!({
            "prompt": "Đặt hàng giỏ hàng.",
            "start_url": site.url("shop/cart.html"),
            "policy_profile": "test",
        })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED, "{task}");
    let id = task["id"].as_str().unwrap().to_owned();

    // The inbox lists it; the task page shows the page with the button outlined.
    viewer.goto(&format!("{base}/approvals")).await;
    let card = viewer
        .wait_text(".approval-box", "the approval in the inbox", |t| {
            t.contains("Approval needed")
        })
        .await;
    assert!(card.contains("left"), "a countdown: {card}");
    viewer.goto(&format!("{base}/tasks/{id}")).await;
    viewer
        .wait_text(".badge", "the waiting state", |t| t == "Awaiting approval")
        .await;
    viewer
        .wait_text("img.approval-shot", "the outlined picture", |_| true)
        .await;
    viewer.shot("a2-approval").await;
    let page = viewer
        .run("read_page", json!({ "filter": "interactive" }))
        .await;
    let note =
        find_ref(&page, "\"Note for the agent (optional)\"").unwrap_or_else(|| panic!("{page}"));
    let refuse = find_ref(&page, "button \"Refuse\"").unwrap();
    viewer
        .run(
            "form_input",
            json!({ "target": { "type": "ref", "ref": note }, "value": "Đừng đặt hàng." }),
        )
        .await;
    viewer
        .run(
            "left_click",
            json!({ "target": { "type": "ref", "ref": refuse } }),
        )
        .await;
    viewer
        .wait_text(".result.ok", "the answer", |t| t.contains("Không đặt hàng"))
        .await;

    let (_, audit) = call_as(
        &s.app,
        admin_token,
        Method::GET,
        &format!("/api/v1/audit?task_id={id}"),
        None,
    )
    .await;
    let rejected = audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "approval.rejected")
        .unwrap_or_else(|| panic!("{audit}"))
        .clone();
    assert_eq!(rejected["actor"], "op");
    assert!(
        rejected["detail"]
            .as_str()
            .unwrap()
            .contains("Đừng đặt hàng.")
    );

    viewer.close().await;
    s.stop().await;
}

/// Research on the fixture site: researchers read a page each and record what it says.
struct ResearchModel {
    stats: String,
    port: String,
}

impl LlmSource for ResearchModel {
    fn choose(&self, _profile: &str) -> Result<LlmChoice, String> {
        let (stats, port) = (self.stats.clone(), self.port.clone());
        let researcher = |url: &str, claim: &str, quote: &str| -> Vec<Step> {
            vec![
                fixed(calls(vec![("navigate", json!({ "url": url }))])),
                fixed(calls(vec![("get_page_text", json!({}))])),
                fixed(calls(vec![(
                    "record_finding",
                    json!({"claim": claim, "evidence_quote": quote, "confidence": 0.9}),
                )])),
                fixed(answer("Done.")),
            ]
        };
        let route = move |setup: &rp_llm::SessionSetup| {
            if setup.task.contains("sub-question: Dân số") {
                researcher(
                    &stats,
                    "Lanh Hải có 2,4 triệu dân (2025)",
                    "dân số của thành phố là 2,4 triệu người",
                )
            } else if setup.task.contains("sub-question: Cảng") {
                researcher(
                    &port,
                    "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm",
                    "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm",
                )
            } else {
                vec![fixed(answer("Nothing to do."))]
            }
        };
        let answers = |r: &rp_llm::StructuredRequest| -> Option<Value> {
            let props = &r.schema["properties"];
            if props.get("subquestions").is_some() {
                Some(json!({"subquestions": [
                    {"question": "Dân số", "keywords": ["dân số"], "source_kind": "official statistics"},
                    {"question": "Cảng", "keywords": ["cảng"], "source_kind": "any"}
                ]}))
            } else if props.get("sections").is_some() {
                Some(json!({"sections": [{"heading": "Trả lời", "sentences": [
                    {"text": "Lanh Hải có 2,4 triệu dân và cảng đón 14 triệu tấn hàng mỗi năm.", "claims": [1, 2]}
                ]}]}))
            } else {
                None
            }
        };
        Ok(LlmChoice {
            provider: Arc::new(rp_testkit::RoutedProvider::new(route).with_answers(answers)),
            actor: ModelSettings {
                model: "scripted".into(),
                effort: Some("low".into()),
                max_tokens: 1000,
                ..Default::default()
            },
            judge: None,
            features: Default::default(),
            options: Default::default(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH) and the built UI (trunk build)"]
async fn the_ui_shows_a_research_tree_its_findings_and_the_report() {
    let dir = TempDir::new();
    let site = FixtureServer::start(fixtures_dir()).await.unwrap();
    let mut config = ServerConfig::new(dir.path().to_path_buf());
    config.web_dir = Some(web_dist());
    config.auth = AuthConfig::disabled();
    config.policy_profiles.push("test".into());
    config.research.search_url = None;
    // The fixture site has a robots.txt; the pages read here are allowed.
    config.research.obey_robots = true;
    let server = Server::start(
        config,
        Arc::new(ResearchModel {
            stats: site.url("research/stats.html"),
            port: site.url("research/port.html"),
        }),
        Arc::new(ChromeSource::new(chrome())),
    )
    .await
    .unwrap();
    let app = server.router();
    let s = listen(TestServer { server, app }).await;
    let base = format!("http://{}", s.addr);

    let (_, task) = call(
        &s.app,
        Method::POST,
        "/api/v1/tasks",
        Some(json!({
            "prompt": "Lanh Hải có bao nhiêu dân và cảng lớn đến đâu?",
            "mode": "research",
            "researchers": 2,
            "policy_profile": "test",
        })),
    )
    .await;
    let id = task["id"].as_str().unwrap().to_owned();
    let mut viewer = Viewer::open(dir.path()).await;
    viewer.goto(&format!("{base}/tasks/{id}")).await;

    let findings = viewer
        .wait_text("table.findings", "both findings", |t| {
            t.contains("2,4 triệu dân") && t.contains("14 triệu tấn")
        })
        .await;
    assert!(findings.contains("research/stats.html"), "{findings}");
    assert!(findings.contains("researcher-"), "{findings}");
    let done = wait_state(&s.app, &id, "succeeded").await;
    assert!(done["answer"].as_str().unwrap().contains("[1]"), "{done}");
    viewer
        .wait_text(".research .exports", "the report links", |t| {
            t.contains("MD") && t.contains("JSON") && t.contains("CSV")
        })
        .await;
    let rows = viewer
        .wait_text(".research ul.task-list", "two finished researchers", |t| {
            t.matches("Succeeded").count() == 2
        })
        .await;
    assert!(
        rows.contains("Your sub-question") || rows.contains("Research question"),
        "{rows}"
    );
    viewer.shot("research").await;

    // A researcher's page says whose sub-task it is.
    let (_, children) = call(
        &s.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/children"),
        None,
    )
    .await;
    let child = children["tasks"][0]["id"].as_str().unwrap().to_owned();
    viewer.goto(&format!("{base}/tasks/{child}")).await;
    viewer
        .wait_text(".task-meta", "the parent link", |t| {
            t.contains("sub-task of a research task")
        })
        .await;
    // The dashboard lists the lead only.
    let (_, list) = call(&s.app, Method::GET, "/api/v1/tasks", None).await;
    assert_eq!(list["tasks"].as_array().unwrap().len(), 1);

    viewer.close().await;
    s.stop().await;
}
