//! End to end with a real Chrome, the fixture sites and a scripted model: the whole harness
//! without an API key. Needs Chrome:
//!
//! ```sh
//! RP_CHROME_PATH=/path/to/chrome RP_CHROME_NO_SANDBOX=1 cargo nextest run -p rp-agent --run-ignored only
//! ```

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rp_agent::{AcceptAll, AgentDeps, TraceWriter, run_task_with_id};
use rp_browser::{Browser, ChromeConfig, Session, SessionFeatures, SessionOptions};
use rp_core::{ApprovalRequest, Approver, FailureKind, Limits, TaskId, TaskSpec, TaskStatus};
use rp_llm::ModelSettings;
use rp_policy::{PolicyConfig, RulePolicy};
use rp_testkit::scripted::{ScriptedProvider, Step, answer, calls, step};
use rp_testkit::{FixtureServer, fixtures_dir};
use serde_json::json;

struct CountingApprover {
    answer: bool,
    asked: AtomicUsize,
}

#[async_trait]
impl Approver for CountingApprover {
    async fn approve(&self, _r: &ApprovalRequest) -> rp_core::ApprovalAnswer {
        self.asked.fetch_add(1, Ordering::SeqCst);
        rp_core::ApprovalAnswer::of(self.answer)
    }
}

struct Env {
    server: FixtureServer,
    browser: Option<Browser>,
    session: Option<Session>,
    approver: Arc<CountingApprover>,
    root: std::path::PathBuf,
}

impl Env {
    async fn new(approve: bool) -> Self {
        Self::with(approve, SessionFeatures::default()).await
    }

    async fn with(approve: bool, features: SessionFeatures) -> Self {
        let server = FixtureServer::start(fixtures_dir()).await.unwrap();
        let cfg = ChromeConfig {
            no_sandbox: std::env::var_os("RP_CHROME_NO_SANDBOX").is_some(),
            ..ChromeConfig::default()
        };
        let browser = Browser::launch(&cfg).await.unwrap();
        let approver = Arc::new(CountingApprover {
            answer: approve,
            asked: AtomicUsize::new(0),
        });
        let root = std::env::temp_dir().join(format!("rp-e2e-{}", TaskId::new()));
        let session = browser
            .new_session(SessionOptions {
                policy: Arc::new(RulePolicy::new(PolicyConfig::load("test").unwrap())),
                approver: approver.clone(),
                download_dir: root.join("downloads"),
                features,
            })
            .await
            .unwrap();
        Self {
            server,
            browser: Some(browser),
            session: Some(session),
            approver,
            root,
        }
    }

    async fn run(
        &mut self,
        path: &str,
        steps: Vec<Step>,
    ) -> (TaskStatus, Option<String>, std::path::PathBuf) {
        let spec = TaskSpec {
            prompt: "scripted".into(),
            start_url: Some(self.server.url(path)),
            limits: Limits {
                max_steps: 20,
                max_duration: Duration::from_secs(120),
                max_cost_usd: 1.0,
            },
            policy_profile: "test".into(),
            model_profile: "scripted".into(),
        };
        let task_id = TaskId::new();
        let trace = Arc::new(TraceWriter::create(&self.root, task_id).unwrap());
        let deps = AgentDeps {
            llm: Arc::new(ScriptedProvider::new(steps)),
            actor: ModelSettings {
                model: "scripted".into(),
                effort: None,
                max_tokens: 1000,
                ..Default::default()
            },
            judge: Arc::new(AcceptAll),
            human: None,
            sinks: vec![trace.clone()],
            trace: Some(trace.clone()),
            control: None,
            options: Default::default(),
        };
        let r = run_task_with_id(task_id, &spec, self.session.as_mut().unwrap(), &deps).await;
        (r.status, r.answer, trace.dir().to_owned())
    }

    fn session(&self) -> &Session {
        self.session.as_ref().unwrap()
    }

    async fn finish(mut self) {
        if let Some(s) = self.session.take() {
            s.close().await;
        }
        if let Some(b) = self.browser.take() {
            b.shutdown().await;
        }
        if std::env::var_os("RP_KEEP_TRACE").is_none() {
            let _ = std::fs::remove_dir_all(&self.root);
        } else {
            eprintln!("trace kept in {}", self.root.display());
        }
    }
}

fn r(reference: &str) -> serde_json::Value {
    json!({ "type": "ref", "ref": reference })
}

/// Reads the whole page; the next step finds its refs in the result.
fn read_all() -> Step {
    step(|_| calls(vec![("read_page", json!({ "filter": "all" }))]))
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn registers_a_member_through_the_form() {
    let mut env = Env::new(true).await;
    let (status, ans, trace) = env
        .run(
            "forms/index.html",
            vec![
                read_all(),
                step(|v| {
                    let f = |n: &str| r(&v.ref_of(n).unwrap_or_else(|| panic!("{n} in {}", v.text())));
                    calls(vec![
                        ("form_input", json!({ "target": f("textbox \"Họ và tên\""), "value": "Lê Thị Hương" })),
                        ("form_input", json!({ "target": f("textbox \"Email\""), "value": "huong.le@example.com" })),
                        ("form_input", json!({ "target": f("textbox \"Số điện thoại\""), "value": "0912345678" })),
                        ("form_input", json!({ "target": f("radio \"Nữ\""), "value": true })),
                        ("form_input", json!({ "target": f("combobox \"Tỉnh/Thành phố\""), "value": "Đà Nẵng" })),
                        ("form_input", json!({ "target": f("checkbox \"Lịch sử\""), "value": true })),
                        ("form_input", json!({ "target": f("checkbox \"Tôi đồng ý"), "value": true })),
                        ("left_click", json!({ "target": f("button \"Tạo tài khoản\"") })),
                        ("get_page_text", json!({})),
                    ])
                }),
                step(|v| {
                    let text = v.text();
                    let code = text.split("Mã thành viên: ").nth(1).map(|s| s.split_whitespace().next().unwrap_or("").to_owned());
                    answer(&format!("Mã thành viên: {}", code.unwrap_or_default()))
                }),
            ],
        )
        .await;
    assert_eq!(status, TaskStatus::Succeeded);
    assert_eq!(ans.as_deref(), Some("Mã thành viên: TV-1020"));
    let result = env.session().text_of("#result").await.unwrap();
    assert!(
        result.contains("huong.le@example.com")
            && result.contains("Đà Nẵng")
            && result.contains("Nữ"),
        "{result}"
    );
    assert!(trace.join("events.jsonl").exists() && trace.join("transcript.json").exists());
    env.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn places_an_order_after_approval() {
    let mut env = Env::new(true).await;
    let (status, ans, _) = env
        .run(
            "shop/index.html",
            vec![
                step(|_| calls(vec![("find", json!({ "query": "Mũ lưỡi trai" }))])),
                step(|v| calls(vec![("left_click", json!({ "target": r(&v.ref_of("link \"Mũ lưỡi trai\"").unwrap()) }))])),
                read_all(),
                step(|v| calls(vec![("left_click", json!({ "target": r(&v.ref_of("button \"Thêm vào giỏ\"").unwrap()) }))])),
                step(|_| calls(vec![("find", json!({ "query": "giỏ hàng" }))])),
                step(|v| calls(vec![("left_click", json!({ "target": r(&v.ref_of("Giỏ hàng (1)").unwrap()) }))])),
                read_all(),
                step(|v| {
                    let f = |n: &str| r(&v.ref_of(n).unwrap_or_else(|| panic!("{n} in {}", v.text())));
                    calls(vec![
                        ("form_input", json!({ "target": f("textbox \"Họ tên\""), "value": "Nguyễn Văn An" })),
                        ("form_input", json!({ "target": f("textbox \"Số điện thoại\""), "value": "0901234567" })),
                        ("form_input", json!({ "target": f("textbox \"Địa chỉ\""), "value": "12 Lê Lợi, Quận 1" })),
                        ("left_click", json!({ "target": f("button \"Đặt hàng\"") })),
                        ("get_page_text", json!({})),
                    ])
                }),
                step(|v| {
                    let text = v.text();
                    let code = text.split_whitespace().find(|w| w.starts_with("DH-")).unwrap_or("").to_owned();
                    answer(&code)
                }),
            ],
        )
        .await;
    assert_eq!(status, TaskStatus::Succeeded);
    assert_eq!(ans.as_deref(), Some("DH-10099"));
    assert_eq!(
        env.approver.asked.load(Ordering::SeqCst),
        1,
        "only the order needs approval"
    );
    env.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_refused_order_is_not_placed() {
    let mut env = Env::new(false).await;
    let (status, _, _) = env
        .run(
            "shop/product.html?id=10",
            vec![
                read_all(),
                step(|v| calls(vec![("left_click", json!({ "target": r(&v.ref_of("button \"Thêm vào giỏ\"").unwrap()) }))])),
                step(|_| calls(vec![("find", json!({ "query": "giỏ hàng" }))])),
                step(|v| calls(vec![("left_click", json!({ "target": r(&v.ref_of("Giỏ hàng (1)").unwrap()) }))])),
                read_all(),
                step(|v| {
                    let f = |n: &str| r(&v.ref_of(n).unwrap());
                    calls(vec![
                        ("form_input", json!({ "target": f("textbox \"Họ tên\""), "value": "Trần Bình" })),
                        ("form_input", json!({ "target": f("textbox \"Số điện thoại\""), "value": "0909000111" })),
                        ("form_input", json!({ "target": f("textbox \"Địa chỉ\""), "value": "5 Hai Bà Trưng" })),
                        ("left_click", json!({ "target": f("button \"Đặt hàng\"") })),
                    ])
                }),
                step(|v| {
                    assert!(v.results[3].is_error, "the refused click is an error result");
                    answer("The order was not placed: the user refused.")
                }),
            ],
        )
        .await;
    assert_eq!(status, TaskStatus::Succeeded);
    let (url, _) = env.session().active_page().await.unwrap();
    assert!(url.ends_with("cart.html"), "{url}");
    assert_eq!(env.approver.asked.load(Ordering::SeqCst), 1);
    env.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn modals_and_tabs_reveal_their_content() {
    let mut env = Env::new(true).await;
    let (status, ans, _) = env
        .run(
            "modals/index.html",
            vec![
                step(|_| calls(vec![("read_page", json!({ "filter": "interactive" }))])),
                step(|v| {
                    calls(vec![
                        (
                            "left_click",
                            json!({ "target": r(&v.ref_of("\"Chấp nhận\"").unwrap()) }),
                        ),
                        (
                            "left_click",
                            json!({ "target": r(&v.ref_of("\"Xem ưu đãi\"").unwrap()) }),
                        ),
                        ("find", json!({ "query": "mã ưu đãi" })),
                    ])
                }),
                step(|v| {
                    // The match is text; its line names the dialog to read.
                    let line = v
                        .text()
                        .lines()
                        .find(|l| l.contains("Mã ưu đãi"))
                        .unwrap_or_default()
                        .to_owned();
                    let dialog = rp_testkit::scripted::find_ref(&line, "dialog")
                        .unwrap_or_else(|| panic!("{}", v.text()));
                    calls(vec![("read_page", json!({ "ref": dialog }))])
                }),
                step(|v| {
                    assert!(v.text().contains("UUDAI-77"), "{}", v.text());
                    calls(vec![("find", json!({ "query": "tab Thông số" }))])
                }),
                step(|v| {
                    // The coupon dialog still covers the page: the click falls back to a DOM click.
                    calls(vec![
                        (
                            "left_click",
                            json!({ "target": r(&v.ref_of("Thông số").unwrap()) }),
                        ),
                        ("find", json!({ "query": "trọng lượng" })),
                    ])
                }),
                step(|v| {
                    let t = v.text();
                    assert!(t.contains("1,2 kg"), "{t}");
                    answer("UUDAI-77, 1,2 kg")
                }),
            ],
        )
        .await;
    assert_eq!(status, TaskStatus::Succeeded, "{ans:?}");
    env.finish().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_chrome_crash_fails_the_task_cleanly() {
    let mut env = Env::new(true).await;
    let browser = env.browser.take().unwrap();
    browser.kill().await;
    let (status, _, _) = env
        .run("forms/index.html", vec![read_all(), read_all()])
        .await;
    assert!(
        matches!(
            status,
            TaskStatus::Failed {
                reason: FailureKind::BrowserCrashed { .. }
            }
        ),
        "{status:?}"
    );
    browser.shutdown().await;
    env.finish().await;
}

/// Everything the process logs, at every level.
#[derive(Clone, Default)]
struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Every file under `dir`, as text.
fn files_under(dir: &std::path::Path) -> Vec<(std::path::PathBuf, String)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let bytes = std::fs::read(&p).unwrap();
                out.push((p, String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
    out
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_secret_never_reaches_the_transcript_events_trace_or_logs() {
    use secrecy::SecretString;

    const SECRET: &str = "demo123";
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        // Everything at trace level, with the same limits as the binaries.
        .with_env_filter(tracing_subscriber::EnvFilter::new(format!(
            "trace,{}",
            rp_browser::QUIET_CDP_LOGS.join(",")
        )))
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let vault_dir = tempfile::tempdir().unwrap();
    let pass = SecretString::from("a passphrase for this test".to_owned());
    let mut vault = rp_policy::Vault::create(&vault_dir.path().join("v.vault"), &pass).unwrap();
    vault
        .set(
            "club",
            &SecretString::from(SECRET.to_owned()),
            &["127.0.0.1".to_owned()],
        )
        .unwrap();
    let mut env = Env::with(
        true,
        SessionFeatures {
            secrets: Some(Arc::new(vault)),
            ..SessionFeatures::default()
        },
    )
    .await;
    let (status, ans, trace) = env
        .run(
            "forms/login.html",
            vec![
                read_all(),
                step(|v| {
                    let f = |n: &str| r(&v.ref_of(n).unwrap_or_else(|| panic!("{n} in {}", v.text())));
                    calls(vec![
                        ("form_input", json!({ "target": f("textbox \"Tên đăng nhập\""), "value": "demo" })),
                        ("form_input", json!({ "target": f("textbox \"Mật khẩu\""), "value": "{{secret:club}}" })),
                        ("left_click", json!({ "target": f("button \"Đăng nhập\"") })),
                        ("get_page_text", json!({})),
                        ("read_page", json!({ "filter": "all" })),
                        ("type", json!({ "text": "{{secret:club}}" })),
                    ])
                }),
                step(|v| answer(&format!("Done: {}", v.text().contains("Xin chào, demo!")))),
            ],
        )
        .await;
    assert_eq!(status, TaskStatus::Succeeded);
    assert_eq!(ans.as_deref(), Some("Done: true"), "the secret signed in");

    let files = files_under(&trace);
    assert!(files.iter().any(|(p, _)| p.ends_with("transcript.json")));
    assert!(files.iter().any(|(p, _)| p.ends_with("events.jsonl")));
    let logs = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(!logs.is_empty(), "the logs were captured");
    let mut found = Vec::new();
    for (path, text) in files
        .iter()
        .map(|(p, t)| (p.display().to_string(), t))
        .chain([("logs".to_owned(), &logs)])
    {
        for (i, line) in text.lines().enumerate() {
            if line.contains(SECRET) {
                found.push(format!(
                    "{path}:{}: {}",
                    i + 1,
                    line.chars().take(300).collect::<String>()
                ));
            }
        }
    }
    println!(
        "scanned {} files and {} bytes of logs",
        files.len(),
        logs.len()
    );
    assert!(
        found.is_empty(),
        "the secret appears in:\n{}",
        found.join("\n")
    );
    env.finish().await;
}
