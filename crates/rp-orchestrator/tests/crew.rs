//! Sub-agents and research without Chrome: a fake web, a routed scripted model, and the
//! real supervisor, budgets, tools and report pipeline.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rp_agent::{AcceptAll, AgentOptions, Executor};
use rp_browser::BatchReport;
use rp_core::{TaskId, TaskStatus, ToolCall, ToolOutcome};
use rp_llm::{ModelSettings, SessionSetup, StructuredRequest};
use rp_memory::{HashEmbedder, SemanticStore};
use rp_orchestrator::{
    Allowance, BrowserLeaser, Budget, ChildTask, Crew, JobOutput, Politeness, ResearchConfig,
    StaticRobots, Supervisor, SupervisorConfig, submit_research,
};
use rp_research::plan::PlanLimits;
use rp_research::{Robots, check_citations};
use rp_testkit::RoutedProvider;
use rp_testkit::scripted::{Step, answer, calls, fixed, step};
use serde_json::{Value, json};

/// Pages of the fake web: URL → text.
fn web() -> HashMap<String, String> {
    let mut w = HashMap::new();
    let mut page = |url: &str, text: &str| w.insert(url.to_owned(), text.to_owned());
    page(
        "https://thongke.gov.test/lanh",
        "Niên giám Lanh Hải\nTheo điều tra năm 2025, dân số của thành phố là 2,4 triệu người.",
    );
    page(
        "https://wiki.test/lanh",
        "Lanh Hải\nDân số khoảng 2,4 triệu người (2025). Diện tích của Lanh Hải là 1.180 km².",
    );
    page(
        "https://cang.test/lanh",
        "Cảng Lanh Hải\nCảng Lanh Hải đón 14 triệu tấn hàng mỗi năm.",
    );
    page(
        "https://blog.test/lanh",
        "Du lịch\nThành phố hơn 3,1 triệu người vào mùa hè.",
    );
    page(
        "https://private.test/secret",
        "Bí mật\nDân số thật là 9 triệu người.",
    );
    w
}

/// A browser on the fake web. Counts open browsers in `open`.
struct FakeBrowser {
    web: Arc<HashMap<String, String>>,
    url: String,
    visited: Vec<String>,
    open: Arc<AtomicUsize>,
}

impl Drop for FakeBrowser {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Executor for FakeBrowser {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let mut report = BatchReport::default();
        for c in calls {
            let outcome = match c.name.as_str() {
                "navigate" => {
                    let url = c.input["url"].as_str().unwrap_or("").to_owned();
                    self.url.clone_from(&url);
                    self.visited.push(url.clone());
                    ToolOutcome::text(c, format!("Navigated to {url}"))
                }
                "get_page_text" => match self.web.get(&self.url) {
                    Some(t) => ToolOutcome::text(c, format!("Title: page\n\n{t}")),
                    None => ToolOutcome::text(c, "Title: search\n\nResults: …"),
                },
                other => ToolOutcome::text(c, format!("{other} done.")),
            };
            report.outcomes.push(outcome);
        }
        report
    }
    async fn page(&self) -> Option<(String, String)> {
        Some((self.url.clone(), "page".into()))
    }
    async fn screenshot(&self) -> Option<Vec<u8>> {
        None
    }
    async fn fingerprint(&self) -> Option<u64> {
        None
    }
    async fn visited(&self) -> Vec<String> {
        self.visited.clone()
    }
}

struct FakeLeaser {
    web: Arc<HashMap<String, String>>,
    open: Arc<AtomicUsize>,
    leased: AtomicUsize,
}

#[async_trait]
impl BrowserLeaser for FakeLeaser {
    async fn lease(&self) -> Result<Box<dyn Executor>, String> {
        self.open.fetch_add(1, Ordering::SeqCst);
        self.leased.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeBrowser {
            web: Arc::clone(&self.web),
            url: "about:blank".into(),
            visited: Vec::new(),
            open: Arc::clone(&self.open),
        }))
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

fn crew(
    llm: Arc<RoutedProvider>,
    leaser: Arc<FakeLeaser>,
    polite: Option<Arc<Politeness>>,
) -> Crew {
    Crew {
        supervisor: Supervisor::new(SupervisorConfig {
            slots: 4,
            quotas: Default::default(),
        }),
        browsers: leaser,
        llm,
        actor: settings(),
        judge: Arc::new(AcceptAll),
        options: AgentOptions::default(),
        polite,
        observer: None,
        user: "tester".into(),
        policy_profile: "default".into(),
        model_profile: "scripted".into(),
        max_fanout: 4,
        child_cap: Allowance {
            cost_usd: 1.0,
            steps: 20,
        },
        child_max_duration: Duration::from_secs(60),
    }
}

fn leaser() -> Arc<FakeLeaser> {
    Arc::new(FakeLeaser {
        web: Arc::new(web()),
        open: Arc::new(AtomicUsize::new(0)),
        leased: AtomicUsize::new(0),
    })
}

/// A researcher: open `url`, read it, record `quote`, answer.
fn researcher(url: &str, claim: &str, quote: &str) -> Vec<Step> {
    vec![
        fixed(calls(vec![("navigate", json!({"url": url}))])),
        fixed(calls(vec![("get_page_text", json!({}))])),
        fixed(calls(vec![(
            "record_finding",
            json!({"claim": claim, "evidence_quote": quote, "confidence": 0.9}),
        )])),
        step(|v| {
            assert!(
                !v.text().contains("not on the current page"),
                "{}",
                v.text()
            );
            answer("Done.")
        }),
    ]
}

/// Routes researchers by their sub-question.
fn route(setup: &SessionSetup) -> Vec<Step> {
    let t = &setup.task;
    if t.contains("sub-question: Dân số chính thức") {
        researcher(
            "https://thongke.gov.test/lanh",
            "Lanh Hải có 2,4 triệu dân (2025)",
            "dân số của thành phố là 2,4 triệu người",
        )
    } else if t.contains("sub-question: Dân số theo bách khoa") {
        researcher(
            "https://wiki.test/lanh",
            "Dân số Lanh Hải là 2,4 triệu người (2025)",
            "Dân số khoảng 2,4 triệu người (2025)",
        )
    } else if t.contains("sub-question: Cảng") {
        researcher(
            "https://cang.test/lanh",
            "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm",
            "đón 14 triệu tấn hàng mỗi năm",
        )
    } else if t.contains("sub-question: Blog") {
        // Tries a page robots.txt forbids, then a quote that is not on the page.
        vec![
            fixed(calls(vec![(
                "navigate",
                json!({"url": "https://private.test/secret"}),
            )])),
            fixed(calls(vec![(
                "navigate",
                json!({"url": "https://blog.test/lanh"}),
            )])),
            fixed(calls(vec![(
                "record_finding",
                json!({"claim": "Dân số Lanh Hải là 9 triệu", "evidence_quote": "Dân số thật là 9 triệu người", "confidence": 0.9}),
            )])),
            fixed(calls(vec![(
                "record_finding",
                json!({"claim": "Dân số Lanh Hải là 3,1 triệu người", "evidence_quote": "Thành phố hơn 3,1 triệu người", "confidence": 0.5}),
            )])),
            fixed(answer("Done.")),
        ]
    } else {
        vec![fixed(answer("Nothing to do."))]
    }
}

fn plan_answer() -> Value {
    json!({"subquestions": [
        {"question": "Dân số chính thức", "keywords": ["dân số Lanh Hải"], "source_kind": "official statistics"},
        {"question": "Dân số theo bách khoa", "keywords": ["Lanh Hải"], "source_kind": "encyclopedia"},
        {"question": "Cảng", "keywords": ["cảng Lanh Hải"], "source_kind": "any"},
        {"question": "Blog", "keywords": ["Lanh Hải blog"], "source_kind": "any"}
    ]})
}

fn answers(r: &StructuredRequest) -> Option<Value> {
    let props = &r.schema["properties"];
    if props.get("subquestions").is_some() {
        Some(plan_answer())
    } else if props.get("sections").is_some() {
        // C1 population (2 sources), C2 port, C3 blog figure, after ranking.
        Some(json!({"sections": [{"heading": "Trả lời", "sentences": [
            {"text": "Lanh Hải có khoảng 2,4 triệu dân (2025).", "claims": [1]},
            {"text": "Cảng đón 14 triệu tấn hàng mỗi năm.", "claims": [2]},
            {"text": "Một blog ghi hơn 3,1 triệu người.", "claims": [3]}
        ]}]}))
    } else if props.get("verdicts").is_some() {
        Some(json!({"verdicts": [
            {"id": 1, "supported": true, "reason": "ok"},
            {"id": 2, "supported": true, "reason": "ok"},
            {"id": 3, "supported": true, "reason": "ok"}
        ]}))
    } else {
        None
    }
}

fn polite() -> Arc<Politeness> {
    let mut rules = HashMap::new();
    rules.insert(
        "https://private.test".to_owned(),
        Arc::new(Robots::parse("User-agent: *\nDisallow: /\n")),
    );
    Arc::new(Politeness {
        robots: Some(Arc::new(StaticRobots(rules))),
        limiter: Arc::new(rp_orchestrator::DomainLimiter::new(
            rp_orchestrator::DomainLimits {
                concurrent: 2,
                min_interval: Duration::from_millis(10),
            },
        )),
    })
}

fn research_config(memory: Option<Arc<Mutex<SemanticStore>>>) -> ResearchConfig {
    ResearchConfig {
        question: "Lanh Hải có bao nhiêu dân?".into(),
        limits: PlanLimits::default(),
        planner: Some(settings()),
        writer: Some(settings()),
        reviewer: Some(settings()),
        extractor: None,
        search_url: Some("https://search.test/?q={q}".into()),
        budget: Allowance {
            cost_usd: 2.0,
            steps: 100,
        },
        memory,
        on_finding: None,
    }
}

#[tokio::test]
async fn research_fans_out_and_cites_only_visited_pages() {
    let llm = Arc::new(RoutedProvider::new(route).with_answers(answers));
    let leaser = leaser();
    let crew = crew(llm.clone(), leaser.clone(), Some(polite()));
    let memory = Arc::new(Mutex::new(SemanticStore::in_memory(Arc::new(
        HashEmbedder::default(),
    ))));
    let handle = submit_research(&crew, "research", research_config(Some(memory.clone()))).unwrap();
    let JobOutput::Research(out) = finished(handle).await else {
        panic!("not a research result")
    };

    assert_eq!(out.researchers.len(), 4);
    assert!(
        out.researchers.iter().all(|r| r.succeeded()),
        "{:?}",
        out.researchers
    );
    // The made-up quote and the forbidden page never became findings.
    assert_eq!(out.findings.len(), 4, "{:#?}", out.findings);
    assert!(out.findings.iter().all(|f| !f.claim.contains("9 triệu")));
    assert_eq!(out.report.claims.len(), 3);
    assert_eq!(out.report.conflicts.len(), 1);
    assert!(out.citations.ok(), "{:?}", out.citations);
    assert_eq!(out.citations.total, 3);
    let visited: Vec<String> = out
        .researchers
        .iter()
        .flat_map(|r| r.visited.clone())
        .collect();
    assert!(
        !visited.iter().any(|u| u.contains("private.test")),
        "robots.txt: {visited:?}"
    );
    assert!(check_citations(&out.report, &visited).ok());
    // Researchers started on the search page with their terms, and got their tools.
    let tasks = llm.tasks();
    assert!(
        tasks
            .iter()
            .any(|t| t.contains("Search terms: cảng Lanh Hải"))
    );
    let setups = llm.setups.lock().unwrap().clone();
    assert!(
        setups
            .iter()
            .all(|s| s.tools.iter().any(|t| t.name == "record_finding"))
    );
    assert!(
        setups
            .iter()
            .all(|s| s.tools.iter().all(|t| t.name != "spawn_subagent"))
    );
    // Every browser came back.
    assert_eq!(leaser.open.load(Ordering::SeqCst), 0);
    assert_eq!(leaser.leased.load(Ordering::SeqCst), 4);

    // The findings are in semantic memory, and the next research on the topic sees them.
    assert_eq!(memory.lock().unwrap().len(), 4);
    let handle = submit_research(&crew, "again", research_config(Some(memory))).unwrap();
    let JobOutput::Research(_) = finished(handle).await else {
        panic!()
    };
    let tasks = llm.tasks();
    assert!(
        tasks.iter().any(|t| t.contains("Earlier research found")),
        "{tasks:?}"
    );
    crew.supervisor.shutdown().await;
}

/// Each turn of the model takes 50 ms; four researchers of four turns each.
#[tokio::test]
async fn four_sub_agents_take_well_under_40_percent_of_the_sequential_time() {
    let llm = Arc::new(RoutedProvider::new(route).with_delay(Duration::from_millis(50)));
    let leaser = leaser();
    let crew = crew(llm, leaser.clone(), None);
    let goals = ["Dân số chính thức", "Dân số theo bách khoa", "Cảng", "Blog"];
    let child = |g: &str| ChildTask {
        label: g.into(),
        goal: format!("sub-question: {g}"),
        start_url: None,
        tools: Vec::new(),
        instructions: None,
        may_spawn: false,
    };
    let budget = || {
        Budget::root(Allowance {
            cost_usd: 10.0,
            steps: 400,
        })
    };
    let parent = root_job(&crew).await;

    let started = Instant::now();
    for g in goals {
        let ends = crew
            .run_children(parent, &budget(), None, vec![child(g)])
            .await
            .unwrap();
        assert_eq!(ends.len(), 1);
    }
    let sequential = started.elapsed();

    let started = Instant::now();
    let ends = crew
        .run_children(
            parent,
            &budget(),
            None,
            goals.iter().map(|g| child(g)).collect(),
        )
        .await
        .unwrap();
    let parallel = started.elapsed();
    assert_eq!(ends.len(), 4);
    let ratio = parallel.as_secs_f64() / sequential.as_secs_f64();
    eprintln!("fan-out of 4: sequential {sequential:?}, parallel {parallel:?}, ratio {ratio:.2}");
    assert!(ratio <= 0.4, "ratio {ratio:.2}");
    assert_eq!(leaser.open.load(Ordering::SeqCst), 0);
    crew.supervisor.shutdown().await;
}

async fn finished(h: rp_orchestrator::JobHandle<JobOutput>) -> JobOutput {
    match h.wait().await {
        rp_orchestrator::JobEnd::Finished(o) => o,
        rp_orchestrator::JobEnd::Cancelled => panic!("cancelled before it started"),
        rp_orchestrator::JobEnd::Panicked(why) => panic!("{why}"),
    }
}

/// A root job that stays running while the test starts children under it.
async fn root_job(crew: &Crew) -> TaskId {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let h = crew
        .supervisor
        .submit(
            rp_orchestrator::JobSpec::root("tester", "parent"),
            move |ctx| async move {
                let _ = tx.send(ctx.id);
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
    std::mem::forget(h);
    rx.await.unwrap()
}

/// Researchers that never finish: every turn navigates again.
fn endless(_: &SessionSetup) -> Vec<Step> {
    (0..10_000)
        .map(|i| {
            fixed(calls(vec![(
                "navigate",
                json!({"url": format!("https://wiki.test/{i}")}),
            )]))
        })
        .collect()
}

#[tokio::test]
async fn cancelling_the_research_stops_every_researcher_within_5_seconds() {
    let llm = Arc::new(
        RoutedProvider::new(endless)
            .with_answers(|r| {
                r.schema["properties"]
                    .get("subquestions")
                    .map(|_| plan_answer())
            })
            .with_delay(Duration::from_millis(20)),
    );
    let leaser = leaser();
    let mut crew = crew(llm, leaser.clone(), None);
    crew.child_cap = Allowance {
        cost_usd: 100.0,
        steps: 10_000,
    };
    let mut cfg = research_config(None);
    cfg.budget.steps = 100_000;
    cfg.budget.cost_usd = 100.0;
    let handle = submit_research(&crew, "research", cfg).unwrap();
    // Wait until all four researchers hold a browser.
    let t0 = Instant::now();
    while leaser.open.load(Ordering::SeqCst) < 4 {
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "researchers did not start"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(crew.supervisor.stats().running_children, 4);
    let cancelled_at = Instant::now();
    handle.cancel();
    let JobOutput::Research(out) = finished(handle).await else {
        panic!()
    };
    let took = cancelled_at.elapsed();
    eprintln!("cancel to all stopped: {took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(out.cancelled);
    assert_eq!(leaser.open.load(Ordering::SeqCst), 0, "contexts given back");
    let stats = crew.supervisor.stats();
    assert_eq!(stats.running_children, 0);
    assert_eq!(stats.running_roots, 0);
    crew.supervisor.shutdown().await;
}

/// A lead that fans out through `spawn_subagent`; its children are at the depth limit and
/// get no such tool.
#[tokio::test]
async fn spawn_subagent_shares_the_budget_and_stops_at_the_depth_limit() {
    let route = |s: &SessionSetup| -> Vec<Step> {
        if s.task.contains("lead: split") {
            assert!(s.tools.iter().any(|t| t.name == "spawn_subagent"));
            vec![
                fixed(calls(vec![(
                    "spawn_subagent",
                    json!({"tasks": [
                        {"goal": "child A", "start_url": "https://wiki.test/lanh"},
                        {"goal": "child B", "start_url": ""},
                        {"goal": "  ", "start_url": ""}
                    ]}),
                )])),
                step(|v| {
                    let t = v.text();
                    assert!(t.contains("2 of 2 sub-agents succeeded"), "{t}");
                    assert!(t.contains("<subagent_answers trust=\"untrusted\">"), "{t}");
                    assert!(t.contains("A found it") && t.contains("B done"), "{t}");
                    answer("All done.")
                }),
            ]
        } else {
            // Depth 2 is the limit (root job 0, lead 1, children 2).
            assert!(
                s.tools.iter().all(|t| t.name != "spawn_subagent"),
                "{}",
                s.task
            );
            if s.task.contains("child A") {
                vec![fixed(answer("A found it"))]
            } else {
                vec![fixed(answer("B done"))]
            }
        }
    };
    let llm = Arc::new(RoutedProvider::new(route));
    let leaser = leaser();
    let crew = crew(llm.clone(), leaser.clone(), None);
    let budget = Budget::root(Allowance {
        cost_usd: 1.0,
        steps: 40,
    });
    let parent = root_job(&crew).await;
    let ends = crew
        .run_children(
            parent,
            &budget,
            None,
            vec![ChildTask {
                label: "lead".into(),
                goal: "lead: split the work".into(),
                start_url: None,
                tools: Vec::new(),
                instructions: None,
                may_spawn: true,
            }],
        )
        .await
        .unwrap();
    let lead = &ends[0];
    let result = lead.result.as_ref().unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded, "{lead:?}");
    assert_eq!(lead.share.steps, 20, "capped by child_cap");
    // The lead's spending, its children's included, came out of its share; nothing is
    // still reserved.
    let spent = budget.spent();
    assert!(
        spent.steps >= result.steps && spent.steps <= lead.share.steps,
        "{spent:?}"
    );
    assert_eq!(budget.left().steps, 40 - spent.steps);
    assert_eq!(leaser.open.load(Ordering::SeqCst), 0);
    assert_eq!(leaser.leased.load(Ordering::SeqCst), 3, "lead, A and B");
    crew.supervisor.shutdown().await;
}
