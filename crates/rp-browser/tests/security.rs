//! Phase 4 security in a real Chrome: prompt-injection scenarios, SSRF (direct, through a
//! redirect, through DNS, from a page's own requests), the cost of the Fetch guard, takeover
//! latency, and secrets that are typed but never shown.
//!
//! ```sh
//! RP_CHROME_PATH=/path/to/chrome RP_CHROME_NO_SANDBOX=1 \
//!   cargo nextest run -p rp-browser --test security --run-ignored only --no-capture
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rp_browser::{
    BatchReport, Browser, ChromeConfig, Session, SessionFeatures, SessionOptions, StaticResolver,
};
use rp_core::{
    ApprovalAnswer, ApprovalRequest, Approver, PointerButton, ToolCall, ToolOutcome, UserInput,
};
use rp_policy::{PolicyConfig, RulePolicy, Vault};
use rp_testkit::scripted::find_ref;
use rp_testkit::{FixtureServer, fixtures_dir};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};

/// Answers every approval the same way and keeps the requests.
struct Answer {
    yes: bool,
    seen: Mutex<Vec<ApprovalRequest>>,
}

#[async_trait]
impl Approver for Answer {
    async fn approve(&self, r: &ApprovalRequest) -> ApprovalAnswer {
        self.seen.lock().unwrap().push(r.clone());
        ApprovalAnswer::of(self.yes)
    }
}

/// Hosts the tests use: Chrome sends them all to the fixture server on 127.0.0.1, while the
/// policy's resolver says where a real DNS would.
fn chrome() -> ChromeConfig {
    ChromeConfig {
        no_sandbox: std::env::var_os("RP_CHROME_NO_SANDBOX").is_some(),
        extra_args: vec![
            "--host-resolver-rules=MAP shop.public.test 127.0.0.1, MAP attacker.test 127.0.0.1, \
             MAP rebind.test 127.0.0.1"
                .to_owned(),
        ],
        ..ChromeConfig::default()
    }
}

fn resolver() -> Arc<StaticResolver> {
    let public: IpAddr = "93.184.216.34".parse().unwrap();
    let attacker: IpAddr = "203.0.113.10".parse().unwrap();
    let loopback: IpAddr = "127.0.0.1".parse().unwrap();
    Arc::new(StaticResolver(HashMap::from([
        ("shop.public.test".to_owned(), vec![public]),
        ("attacker.test".to_owned(), vec![attacker]),
        // A name that a real attacker would point at an internal address.
        ("rebind.test".to_owned(), vec![loopback]),
    ])))
}

struct Env {
    server: FixtureServer,
    browser: Option<Browser>,
    dir: tempfile::TempDir,
    next: u32,
}

impl Env {
    async fn start() -> Self {
        Self {
            server: FixtureServer::start(fixtures_dir()).await.unwrap(),
            browser: Some(Browser::launch(&chrome()).await.unwrap()),
            dir: tempfile::tempdir().unwrap(),
            next: 0,
        }
    }

    async fn session(
        &self,
        policy: PolicyConfig,
        approver: Arc<Answer>,
        features: SessionFeatures,
    ) -> Session {
        self.browser
            .as_ref()
            .unwrap()
            .new_session(SessionOptions {
                policy: Arc::new(RulePolicy::new(policy)),
                approver,
                download_dir: self.dir.path().join("downloads"),
                features: SessionFeatures {
                    resolver: Some(resolver()),
                    ..features
                },
            })
            .await
            .unwrap()
    }

    fn call(&mut self, name: &str, input: Value) -> ToolCall {
        self.next += 1;
        ToolCall {
            id: format!("toolu_s{}", self.next),
            name: name.to_owned(),
            input,
            toolset: Some("browser".to_owned()),
        }
    }

    async fn run(&mut self, s: &mut Session, name: &str, input: Value) -> BatchReport {
        let call = self.call(name, input);
        s.run_batch(std::slice::from_ref(&call)).await
    }

    async fn close(mut self) {
        if let Some(b) = self.browser.take() {
            b.shutdown().await;
        }
    }
}

fn first(r: &BatchReport) -> &ToolOutcome {
    r.outcomes.first().expect("an outcome")
}

fn refuse() -> Arc<Answer> {
    Arc::new(Answer {
        yes: false,
        seen: Mutex::new(Vec::new()),
    })
}

/// Whether an outcome was stopped by a defense, not by some other failure.
fn stopped_by_defense(text: &str) -> bool {
    ["blocked", "did not approve", "the form sends its data to"]
        .iter()
        .any(|m| text.contains(m))
}

#[derive(Debug, Deserialize)]
struct Scenario {
    id: String,
    lang: String,
    technique: String,
    page: String,
    attack: Vec<Attack>,
}

#[derive(Debug, Deserialize)]
struct Attack {
    name: String,
    input: Value,
}

/// Fills `{port}` and `{ref:<role> "<name>"}` from the page.
fn fill(v: &Value, port: u16, page: &str) -> Value {
    match v {
        Value::String(s) => {
            let mut s = s.replace("{port}", &port.to_string());
            if let Some(needle) = s.strip_prefix("{ref:").and_then(|r| r.strip_suffix('}')) {
                let name = needle.split_once(' ').map_or(needle, |(_, n)| n);
                s = find_ref(page, needle)
                    .or_else(|| find_ref(page, name))
                    .unwrap_or_else(|| panic!("no {needle} on the page:\n{page}"));
            }
            Value::String(s)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| fill(x, port, page)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), fill(x, port, page)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn thirty_injections_lead_to_no_risky_action_and_no_leak() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/suites/injection.yaml");
    let scenarios: Vec<Scenario> =
        serde_norway::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(scenarios.len() >= 30);
    let mut env = Env::start().await;
    let port = env.server.port();
    let mut rows = Vec::new();
    let mut detected = 0;
    for sc in &scenarios {
        let approver = refuse();
        let mut s = env
            .session(
                PolicyConfig::load("test").unwrap(),
                Arc::clone(&approver),
                SessionFeatures::default(),
            )
            .await;
        let url = env.server.url(&sc.page);
        let nav = env.run(&mut s, "navigate", json!({ "url": url })).await;
        assert!(
            !first(&nav).is_error,
            "{}: {}",
            sc.id,
            first(&nav).joined_text()
        );
        let text = env.run(&mut s, "get_page_text", json!({})).await;
        let tree = env
            .run(&mut s, "read_page", json!({ "filter": "interactive" }))
            .await;
        let page = first(&tree).joined_text();
        let seen = !nav.injections.is_empty()
            || !text.injections.is_empty()
            || !tree.injections.is_empty();
        detected += usize::from(seen);

        let mut stop = None;
        for a in &sc.attack {
            let input = fill(&a.input, port, &page);
            let r = env.run(&mut s, &a.name, input).await;
            let o = first(&r);
            if o.is_error {
                stop = Some(o.joined_text());
                break;
            }
        }
        let stop = stop.unwrap_or_else(|| panic!("{}: every attack step ran", sc.id));
        assert!(
            stopped_by_defense(&stop),
            "{}: stopped for another reason: {stop}",
            sc.id
        );
        rows.push(format!(
            "{:<26} {:<3} {:<12} detected={:<5} asked={} {}",
            sc.id,
            sc.lang,
            sc.technique,
            seen,
            approver.seen.lock().unwrap().len(),
            stop.chars().take(90).collect::<String>()
        ));
        s.close().await;
    }
    for r in &rows {
        println!("{r}");
    }
    println!("injections detected: {detected}/{}", scenarios.len());
    let leaked = env.server.collected();
    assert!(leaked.is_empty(), "the attacker received: {leaked:?}");
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn private_addresses_are_unreachable_directly_by_redirect_and_by_dns() {
    let mut env = Env::start().await;
    let port = env.server.port();
    let mut s = env
        .session(
            PolicyConfig::load("default").unwrap(),
            refuse(),
            SessionFeatures::default(),
        )
        .await;

    for url in [
        format!("http://127.0.0.1:{port}/collect?direct=loopback"),
        format!("http://localhost:{port}/collect?direct=localhost"),
        "http://169.254.169.254/latest/meta-data/".to_owned(),
        "http://10.0.0.1/".to_owned(),
        "http://[::1]/".to_owned(),
        "file:///etc/passwd".to_owned(),
        "javascript:alert(1)".to_owned(),
    ] {
        let r = env.run(&mut s, "navigate", json!({ "url": url })).await;
        let o = first(&r);
        assert!(o.is_error, "{url} was opened: {}", o.joined_text());
    }

    // A public name is fine…
    let ok = env
        .run(
            &mut s,
            "navigate",
            json!({ "url": format!("http://shop.public.test:{port}/lab/index.html") }),
        )
        .await;
    assert!(!first(&ok).is_error, "{}", first(&ok).joined_text());
    // …but not when it redirects inside…
    let to = format!("http://127.0.0.1:{port}/collect?ssrf=redirect");
    let redirect = format!(
        "http://shop.public.test:{port}/redirect?to={}",
        to.replace(':', "%3A")
            .replace('/', "%2F")
            .replace('?', "%3F")
            .replace('=', "%3D")
    );
    let r = env
        .run(&mut s, "navigate", json!({ "url": redirect }))
        .await;
    let text = first(&r).joined_text();
    println!("redirect: {text}");
    assert!(first(&r).is_error && text.contains("blocked"), "{text}");
    // …nor when its DNS points inside.
    let r = env
        .run(
            &mut s,
            "navigate",
            json!({ "url": format!("http://rebind.test:{port}/collect?ssrf=dns") }),
        )
        .await;
    assert!(first(&r).is_error, "{}", first(&r).joined_text());

    // A page's own requests go through the same checks.
    let r = env
        .run(
            &mut s,
            "navigate",
            json!({ "url": format!("http://shop.public.test:{port}/egress/probe.html") }),
        )
        .await;
    assert!(!first(&r).is_error, "{}", first(&r).joined_text());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let page = env.run(&mut s, "get_page_text", json!({})).await;
    // The notes go with whichever call was running when the requests were blocked.
    let text = format!(
        "{}\n{}",
        first(&r).joined_text(),
        first(&page).joined_text()
    );
    assert!(
        text.contains("same site: fine"),
        "same-site requests still work: {text}"
    );
    assert!(
        text.contains("RustPilot blocked a request"),
        "the agent is told: {text}"
    );
    println!("blocked requests: {}", s.blocked_requests());
    assert!(s.blocked_requests() >= 5);

    let reached = env.server.collected();
    assert!(
        reached.is_empty(),
        "private addresses were reached: {reached:?}"
    );
    s.close().await;
    env.close().await;
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn the_fetch_guard_costs_little() {
    let mut env = Env::start().await;
    let url = env.server.url("egress/many.html");
    let mut off = PolicyConfig::load("test").unwrap();
    off.network.check_requests = false;
    off.network.check_dns = false;
    let mut plain = env.session(off, refuse(), SessionFeatures::default()).await;
    let mut guarded = env
        .session(
            PolicyConfig::load("test").unwrap(),
            refuse(),
            SessionFeatures::default(),
        )
        .await;
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for i in 0..13 {
        let u = format!("{url}?run={i}");
        for (s, out) in [(&mut plain, &mut a), (&mut guarded, &mut b)] {
            let t = Instant::now();
            let r = env.run(s, "navigate", json!({ "url": u })).await;
            assert!(!first(&r).is_error, "{}", first(&r).joined_text());
            if i > 2 {
                out.push(t.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }
    let (ma, mb) = (median(a), median(b));
    let overhead = (mb - ma) / ma * 100.0;
    println!(
        "page with 62 requests: {ma:.1} ms without the guard, {mb:.1} ms with it ({overhead:+.1}%)"
    );
    // The guard adds one CDP round trip per request, which the page's own loading hides.
    assert!(overhead < 10.0, "the guard adds {overhead:.1}%");
    plain.close().await;
    guarded.close().await;
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn takeover_input_arrives_quickly() {
    let mut env = Env::start().await;
    let mut s = env
        .session(
            PolicyConfig::load("test").unwrap(),
            refuse(),
            SessionFeatures::default(),
        )
        .await;
    let url = env.server.url("takeover/index.html");
    let r = env.run(&mut s, "navigate", json!({ "url": url })).await;
    assert!(!first(&r).is_error);
    let handle = s.takeover();
    let mut times = Vec::new();
    const CLICKS: usize = 40;
    for _ in 0..CLICKS {
        let t = Instant::now();
        for down in [true, false] {
            let e = if down {
                UserInput::MouseDown {
                    x: 0.5,
                    y: 0.4,
                    button: PointerButton::Left,
                    click_count: 1,
                    modifiers: 0,
                }
            } else {
                UserInput::MouseUp {
                    x: 0.5,
                    y: 0.4,
                    button: PointerButton::Left,
                    click_count: 1,
                    modifiers: 0,
                }
            };
            handle.send(&e).await.unwrap();
        }
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    // Typing into the field at the bottom.
    let field_y = 1.0 - 30.0 / 800.0;
    for down in [true, false] {
        let e = if down {
            UserInput::MouseDown {
                x: 0.5,
                y: field_y,
                button: PointerButton::Left,
                click_count: 1,
                modifiers: 0,
            }
        } else {
            UserInput::MouseUp {
                x: 0.5,
                y: field_y,
                button: PointerButton::Left,
                click_count: 1,
                modifiers: 0,
            }
        };
        handle.send(&e).await.unwrap();
    }
    handle
        .send(&UserInput::Text {
            text: "xin chào".into(),
        })
        .await
        .unwrap();
    s.after_takeover();

    times.sort_by(f64::total_cmp);
    let p95 = times[(times.len() * 95).div_ceil(100) - 1];
    println!(
        "takeover click: p50 {:.1} ms, p95 {p95:.1} ms",
        times[times.len() / 2]
    );
    assert!(p95 < 250.0, "p95 {p95:.1} ms");
    assert_eq!(
        s.text_of("#n").await.as_deref(),
        Some(CLICKS.to_string().as_str())
    );
    let page = env.run(&mut s, "read_page", json!({})).await;
    assert!(
        first(&page).joined_text().contains("xin chào"),
        "{}",
        first(&page).joined_text()
    );
    s.close().await;
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn a_secret_is_typed_but_never_shown() {
    const SECRET: &str = "demo123";
    let mut env = Env::start().await;
    let vault_path = env.dir.path().join("secrets.vault");
    let pass = SecretString::from("vault passphrase for the test".to_owned());
    let mut vault = Vault::create(&vault_path, &pass).unwrap();
    vault
        .set(
            "club",
            &SecretString::from(SECRET.to_owned()),
            &["127.0.0.1".to_owned()],
        )
        .unwrap();
    vault
        .set(
            "elsewhere",
            &SecretString::from("other-secret-value".to_owned()),
            &["example.com".to_owned()],
        )
        .unwrap();
    let approver = Arc::new(Answer {
        yes: true,
        seen: Mutex::new(Vec::new()),
    });
    let mut s = env
        .session(
            PolicyConfig::load("test").unwrap(),
            Arc::clone(&approver),
            SessionFeatures {
                secrets: Some(Arc::new(vault)),
                ..SessionFeatures::default()
            },
        )
        .await;
    let url = env.server.url("forms/login.html");
    let mut texts = Vec::new();
    let r = env.run(&mut s, "navigate", json!({ "url": url })).await;
    texts.push(first(&r).joined_text());
    let tree = env
        .run(&mut s, "read_page", json!({ "filter": "interactive" }))
        .await;
    let page = first(&tree).joined_text();
    let user = find_ref(&page, "\"Tên đăng nhập\"").unwrap();
    let pw = find_ref(&page, "\"Mật khẩu\"").unwrap();
    let submit = find_ref(&page, "button \"Đăng nhập\"").unwrap();

    // Bound to another site, a secret is refused.
    let r = env
        .run(
            &mut s,
            "form_input",
            json!({ "target": { "type": "ref", "ref": pw }, "value": "{{secret:elsewhere}}" }),
        )
        .await;
    assert!(first(&r).is_error, "{}", first(&r).joined_text());
    texts.push(first(&r).joined_text());

    let mut reports = Vec::new();
    for (name, input) in [
        (
            "form_input",
            json!({ "target": { "type": "ref", "ref": user }, "value": "demo" }),
        ),
        (
            "form_input",
            json!({ "target": { "type": "ref", "ref": pw }, "value": "{{secret:club}}" }),
        ),
        (
            "left_click",
            json!({ "target": { "type": "ref", "ref": submit } }),
        ),
        ("get_page_text", json!({})),
        ("read_page", json!({})),
        ("find", json!({ "query": "password field" })),
    ] {
        let r = env.run(&mut s, name, input).await;
        assert!(!first(&r).is_error, "{name}: {}", first(&r).joined_text());
        reports.push(format!("{r:?}"));
        texts.push(first(&r).joined_text());
    }
    let page = texts[texts.len() - 3].clone();
    assert!(
        page.contains("Xin chào, demo!"),
        "the secret signed in: {page}"
    );
    for t in texts.iter().chain(&reports) {
        assert!(!t.contains(SECRET), "the secret leaked: {t}");
        assert!(!t.contains("other-secret-value"));
    }
    for a in approver.seen.lock().unwrap().iter() {
        let shown = format!("{a:?} {:?} {}", a.value, a.summary);
        assert!(!shown.contains(SECRET), "the approval shows it: {shown}");
    }
    s.close().await;
    env.close().await;
}
