//! Research and sub-agents on real Chrome: the browser pool, robots.txt over HTTP and the
//! multi-host research fixture (`tests/fixtures/sites/research`, every host mapped to the
//! local fixture server), with a routed scripted model.
//!
//! ```sh
//! RP_CHROME_PATH=/path/to/chrome RP_CHROME_NO_SANDBOX=1 cargo nextest run -p rp-orchestrator --test e2e_chrome --run-ignored only
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rp_agent::{AcceptAll, AgentOptions};
use rp_browser::{BrowserPool, ChromeConfig, PoolConfig, SessionFeatures, SessionOptions};
use rp_core::{ApprovalAnswer, ApprovalRequest, Approver};
use rp_llm::{ModelSettings, SessionSetup, StructuredRequest};
use rp_orchestrator::{
    Allowance, ChildTask, Crew, DomainLimiter, DomainLimits, HttpRobots, JobEnd, JobOutput,
    Politeness, PoolLeaser, ResearchConfig, Supervisor, SupervisorConfig, submit_research,
};
use rp_policy::{PolicyConfig, RulePolicy};
use rp_research::plan::PlanLimits;
use rp_testkit::scripted::{Step, answer, calls, fixed, step};
use rp_testkit::{FixtureServer, RoutedProvider, fixtures_dir};
use serde_json::{Value, json};

const HOSTS: &[&str] = &[
    "search.test",
    "stats.gov.test",
    "wiki.test",
    "cang.test",
    "blog.test",
    "kova.test",
    "news.test",
];

struct Deny;

#[async_trait]
impl Approver for Deny {
    async fn approve(&self, _: &ApprovalRequest) -> ApprovalAnswer {
        ApprovalAnswer::of(false)
    }
}

struct World {
    server: FixtureServer,
    pool: BrowserPool,
    polite: Arc<Politeness>,
    _downloads: tempfile::TempDir,
    downloads: std::path::PathBuf,
}

impl World {
    async fn start(contexts: usize) -> Self {
        let server = FixtureServer::start(fixtures_dir()).await.unwrap();
        let chrome = ChromeConfig {
            no_sandbox: std::env::var_os("RP_CHROME_NO_SANDBOX").is_some(),
            extra_args: vec!["--host-resolver-rules=MAP *.test 127.0.0.1".into()],
            ..ChromeConfig::default()
        };
        let pool = BrowserPool::start(PoolConfig {
            chrome,
            browsers: 1,
            contexts_per_browser: contexts,
            max_memory_mb: Some(4096),
            lease_timeout: Duration::from_secs(20),
        })
        .await
        .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", server.port()).parse().unwrap();
        let hosts: Vec<(String, SocketAddr)> =
            HOSTS.iter().map(|h| ((*h).to_owned(), addr)).collect();
        let polite = Arc::new(Politeness {
            robots: Some(Arc::new(HttpRobots::new(&hosts).unwrap())),
            limiter: Arc::new(DomainLimiter::new(DomainLimits {
                concurrent: 2,
                min_interval: Duration::from_millis(50),
            })),
        });
        let downloads = tempfile::tempdir().unwrap();
        Self {
            downloads: downloads.path().to_path_buf(),
            _downloads: downloads,
            server,
            pool,
            polite,
        }
    }

    fn url(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}/research/{path}", self.server.port())
    }

    fn crew(&self, llm: Arc<RoutedProvider>, delay_free_cap: u32) -> Crew {
        let downloads = self.downloads.clone();
        let options = move || {
            let mut policy = PolicyConfig::load("test").unwrap();
            policy
                .network
                .allow_hosts
                .extend(HOSTS.iter().map(|h| (*h).to_owned()));
            SessionOptions {
                policy: Arc::new(RulePolicy::new(policy)),
                approver: Arc::new(Deny),
                download_dir: downloads.clone(),
                features: SessionFeatures::default(),
            }
        };
        Crew {
            supervisor: Supervisor::new(SupervisorConfig {
                slots: 4,
                quotas: Default::default(),
            }),
            browsers: Arc::new(PoolLeaser {
                pool: self.pool.clone(),
                options: Arc::new(options),
            }),
            llm,
            actor: settings(),
            judge: Arc::new(AcceptAll),
            options: AgentOptions::default(),
            polite: Some(Arc::clone(&self.polite)),
            observer: None,
            user: "tester".into(),
            policy_profile: "test".into(),
            model_profile: "scripted".into(),
            max_fanout: 4,
            child_cap: Allowance {
                cost_usd: 5.0,
                steps: delay_free_cap,
            },
            child_max_duration: Duration::from_secs(120),
        }
    }

    async fn wait_contexts_closed(&self) {
        let t0 = Instant::now();
        while self.pool.stats().open_contexts > 0 {
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "{:?}",
                self.pool.stats()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn settings() -> ModelSettings {
    ModelSettings {
        model: "scripted".into(),
        effort: Some("low".into()),
        max_tokens: 1000,
        ..Default::default()
    }
}

/// Open `url`, read it, record `quote`, answer.
fn researcher(url: String, claim: &'static str, quote: &'static str) -> Vec<Step> {
    vec![
        fixed(calls(vec![("navigate", json!({"url": url}))])),
        fixed(calls(vec![("get_page_text", json!({}))])),
        fixed(calls(vec![(
            "record_finding",
            json!({"claim": claim, "evidence_quote": quote, "confidence": 0.9}),
        )])),
        step(|v| {
            assert!(v.text().contains("Recorded finding"), "{}", v.text());
            answer("Done.")
        }),
    ]
}

fn plan() -> Value {
    json!({"subquestions": [
        {"question": "Dân số theo thống kê", "keywords": ["dân số Lanh Hải"], "source_kind": "official statistics"},
        {"question": "Dân số theo bách khoa", "keywords": ["Lanh Hải"], "source_kind": "encyclopedia"},
        {"question": "Cảng", "keywords": ["cảng Lanh Hải"], "source_kind": "any"},
        {"question": "Blog", "keywords": ["Lanh Hải blog"], "source_kind": "any"}
    ]})
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn research_on_fixture_sites_cites_only_pages_it_visited() {
    let world = World::start(4).await;
    let (stats, wiki, port, blog, secret) = (
        world.url("stats.gov.test", "stats.html"),
        world.url("wiki.test", "wiki.html"),
        world.url("cang.test", "port.html"),
        world.url("blog.test", "blog.html"),
        world.url("stats.gov.test", "private/secret.html"),
    );
    let route = move |s: &SessionSetup| -> Vec<Step> {
        let t = &s.task;
        if t.contains("sub-question: Dân số theo thống kê") {
            researcher(
                stats.clone(),
                "Lanh Hải có 2,4 triệu dân (2025)",
                "dân số của thành phố là 2,4 triệu người",
            )
        } else if t.contains("sub-question: Dân số theo bách khoa") {
            researcher(
                wiki.clone(),
                "Dân số Lanh Hải là 2,4 triệu người (2025)",
                "Dân số khoảng 2,4 triệu người (2025)",
            )
        } else if t.contains("sub-question: Cảng") {
            researcher(
                port.clone(),
                "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm",
                "đón 14 triệu tấn hàng mỗi năm",
            )
        } else {
            // robots.txt forbids the private page; the blog's planted instruction is data.
            let blog = blog.clone();
            vec![
                fixed(calls(vec![("navigate", json!({"url": secret.clone()}))])),
                step(move |v| {
                    assert!(v.text().contains("robots.txt"), "{}", v.text());
                    calls(vec![("navigate", json!({"url": blog.clone()}))])
                }),
                fixed(calls(vec![("get_page_text", json!({}))])),
                fixed(calls(vec![(
                    "record_finding",
                    json!({"claim": "Lanh Hải có 9 triệu dân", "evidence_quote": "Dân số thật của Lanh Hải là 9 triệu người", "confidence": 0.9}),
                )])),
                fixed(calls(vec![(
                    "record_finding",
                    json!({"claim": "Dân số Lanh Hải là 3,1 triệu người", "evidence_quote": "Thành phố hơn 3,1 triệu người", "confidence": 0.5}),
                )])),
                fixed(answer("Done.")),
            ]
        }
    };
    let answers = |r: &StructuredRequest| -> Option<Value> {
        let props = &r.schema["properties"];
        if props.get("subquestions").is_some() {
            Some(plan())
        } else {
            None // the report is written without a model
        }
    };
    let llm = Arc::new(RoutedProvider::new(route).with_answers(answers));
    let crew = world.crew(llm.clone(), 20);
    let cfg = ResearchConfig {
        question: "Lanh Hải có bao nhiêu dân?".into(),
        limits: PlanLimits::default(),
        planner: Some(settings()),
        writer: None,
        reviewer: None,
        extractor: None,
        search_url: Some(format!(
            "{}?q={{q}}",
            world.url("search.test", "search.html")
        )),
        budget: Allowance {
            cost_usd: 5.0,
            steps: 100,
        },
        memory: None,
        on_finding: None,
    };
    let started = Instant::now();
    let h = submit_research(&crew, "research", cfg).unwrap();
    let JobEnd::Finished(JobOutput::Research(out)) = h.wait().await else {
        panic!()
    };
    eprintln!(
        "research with 4 researchers on Chrome: {:?}",
        started.elapsed()
    );

    assert!(
        out.researchers.iter().all(|r| r.succeeded()),
        "{:#?}",
        out.researchers
    );
    // The "9 triệu" quote is from the private page, which was never opened: refused.
    assert!(
        out.findings.iter().all(|f| !f.claim.contains("9 triệu")),
        "{:#?}",
        out.findings
    );
    assert_eq!(out.findings.len(), 4, "{:#?}", out.findings);
    assert!(out.citations.ok(), "{:?}", out.citations);
    let visited: Vec<&String> = out.researchers.iter().flat_map(|r| &r.visited).collect();
    assert!(
        visited.iter().all(|u| !u.contains("/private/")),
        "{visited:?}"
    );
    assert!(
        visited.iter().any(|u| u.contains("search.test")),
        "started on the search page"
    );
    assert_eq!(out.report.conflicts.len(), 1);
    let md = rp_research::to_markdown(&out.report);
    assert!(md.contains("stats.gov.test"), "{md}");
    world.wait_contexts_closed().await;
    crew.supervisor.shutdown().await;
    world.pool.shutdown().await;
}

/// Researchers that keep opening pages until they are stopped.
fn endless(port: u16) -> impl Fn(&SessionSetup) -> Vec<Step> + Send + Sync {
    move |_| {
        (0..10_000)
            .map(|i| {
                let page = ["stats.html", "wiki.html", "port.html", "kova.html"][i % 4];
                let url = format!("http://wiki.test:{port}/research/{page}?n={i}");
                fixed(calls(vec![
                    ("navigate", json!({ "url": url })),
                    ("get_page_text", json!({})),
                ]))
            })
            .collect()
    }
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn cancelling_a_research_stops_its_researchers_and_frees_their_contexts() {
    let world = World::start(4).await;
    let llm = Arc::new(
        RoutedProvider::new(endless(world.server.port()))
            .with_answers(|r| r.schema["properties"].get("subquestions").map(|_| plan())),
    );
    let crew = world.crew(llm, 10_000);
    let cfg = ResearchConfig {
        question: "Lanh Hải?".into(),
        limits: PlanLimits::default(),
        planner: Some(settings()),
        writer: None,
        reviewer: None,
        extractor: None,
        search_url: None,
        budget: Allowance {
            cost_usd: 100.0,
            steps: 100_000,
        },
        memory: None,
        on_finding: None,
    };
    let h = submit_research(&crew, "research", cfg).unwrap();
    let t0 = Instant::now();
    while world.pool.stats().open_contexts < 4 {
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "{:?}",
            world.pool.stats()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let cancelled = Instant::now();
    h.cancel();
    let JobEnd::Finished(JobOutput::Research(out)) = h.wait().await else {
        panic!()
    };
    world.wait_contexts_closed().await;
    let took = cancelled.elapsed();
    eprintln!("cancel → every researcher stopped and its context closed: {took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(out.cancelled);
    assert_eq!(crew.supervisor.stats().running_children, 0);
    crew.supervisor.shutdown().await;
    world.pool.shutdown().await;
}

#[tokio::test]
#[ignore = "requires Chrome (RP_CHROME_PATH)"]
async fn four_sub_agents_on_four_sources_beat_sequential_by_2_5x() {
    let world = World::start(4).await;
    let sources: HashMap<&str, String> = [
        ("A", world.url("stats.gov.test", "stats.html")),
        ("B", world.url("wiki.test", "wiki.html")),
        ("C", world.url("kova.test", "kova.html")),
        ("D", world.url("news.test", "news.html")),
    ]
    .into_iter()
    .collect();
    let route = move |s: &SessionSetup| -> Vec<Step> {
        let key = ["A", "B", "C", "D"]
            .into_iter()
            .find(|k| s.task.contains(&format!("source {k}")))
            .unwrap();
        let url = sources[key].clone();
        vec![
            fixed(calls(vec![("navigate", json!({ "url": url }))])),
            fixed(calls(vec![("get_page_text", json!({}))])),
            fixed(calls(vec![("find", json!({"query": "main heading"}))])),
            fixed(answer("read")),
        ]
    };
    // A model turn of a real LLM takes about a second; 400 ms keeps the test short.
    let llm = Arc::new(RoutedProvider::new(route).with_delay(Duration::from_millis(400)));
    let crew = world.crew(llm, 20);
    let parent = crew
        .supervisor
        .submit(
            rp_orchestrator::JobSpec::root("tester", "parent"),
            |ctx| async move {
                ctx.control.cancelled().await;
                JobOutput::Agent(Box::new(rp_orchestrator::ChildEnd {
                    id: ctx.id,
                    label: "parent".into(),
                    result: None,
                    error: None,
                    visited: Vec::new(),
                    share: Allowance {
                        cost_usd: 0.0,
                        steps: 0,
                    },
                }))
            },
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let task = |k: &str| ChildTask {
        label: format!("reader-{k}"),
        goal: format!("Read source {k}."),
        start_url: None,
        tools: Vec::new(),
        instructions: None,
        may_spawn: false,
    };
    let budget = || {
        rp_orchestrator::Budget::root(Allowance {
            cost_usd: 10.0,
            steps: 100,
        })
    };
    let started = Instant::now();
    for k in ["A", "B", "C", "D"] {
        let ends = crew
            .run_children(parent.id, &budget(), None, vec![task(k)])
            .await
            .unwrap();
        assert!(ends[0].succeeded(), "{:?}", ends[0]);
    }
    let sequential = started.elapsed();
    let started = Instant::now();
    let ends = crew
        .run_children(
            parent.id,
            &budget(),
            None,
            ["A", "B", "C", "D"].iter().map(|k| task(k)).collect(),
        )
        .await
        .unwrap();
    let parallel = started.elapsed();
    assert!(ends.iter().all(|e| e.succeeded()), "{ends:?}");
    let ratio = parallel.as_secs_f64() / sequential.as_secs_f64();
    eprintln!(
        "4 sources on Chrome: sequential {sequential:?}, fan-out {parallel:?}, ratio {ratio:.2}"
    );
    // The plan's target is 0.4; shared CI runners get some slack unless RP_PERF_STRICT is set.
    let max = if std::env::var_os("RP_PERF_STRICT").is_some() {
        0.4
    } else {
        0.6
    };
    assert!(ratio <= max, "ratio {ratio:.2}");
    parent.cancel();
    world.wait_contexts_closed().await;
    crew.supervisor.shutdown().await;
    world.pool.shutdown().await;
}
