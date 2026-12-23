//! Phase 3 parts of the agent loop with a fake browser and a scripted model: the planner,
//! `update_plan` and `save_finding`, retries of temporary API failures, loops that lead to a new
//! plan, recovery hints, compaction, site hints and long runs.

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use rp_agent::{
    AcceptAll, AgentDeps, AgentOptions, EventSink, Executor, LlmJudge, RetryPolicy, run_task,
};
use rp_browser::BatchReport;
use rp_core::{
    EventEnvelope, FailureKind, Limits, PlanStatus, TaskEvent, TaskSpec, TaskStatus, ToolCall,
    ToolOutcome,
};
use rp_llm::{LlmError, ModelSettings, Usage};
use rp_memory::HintStore;
use rp_testkit::scripted::{ScriptedProvider, Step, answer, calls, fixed, step};
use serde_json::{Value, json};

/// A browser on one page. Calls listed in `fail` return that error text.
#[derive(Default)]
struct FakeBrowser {
    calls: Vec<ToolCall>,
    fail: HashMap<String, String>,
    /// The page fingerprint; `None` for a browser that cannot tell.
    fingerprint: Option<u64>,
}

#[async_trait]
impl Executor for FakeBrowser {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let mut report = BatchReport::default();
        for c in calls {
            self.calls.push(c.clone());
            let outcome = match self.fail.get(&c.name) {
                Some(err) => ToolOutcome::error(c, err.clone()),
                None => match c.name.as_str() {
                    "read_page" => {
                        ToolOutcome::text(c, "heading \"Shop\" [ref_1]\nbutton \"Buy\" [ref_2]")
                    }
                    other => ToolOutcome::text(c, format!("{other} done.")),
                },
            };
            report.outcomes.push(outcome);
        }
        report
    }

    async fn page(&self) -> Option<(String, String)> {
        Some(("https://www.shop.test/item".into(), "Shop".into()))
    }

    async fn screenshot(&self) -> Option<Vec<u8>> {
        None
    }

    async fn fingerprint(&self) -> Option<u64> {
        self.fingerprint
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<TaskEvent>>);

impl EventSink for Events {
    fn emit(&self, e: &EventEnvelope) {
        self.0.lock().unwrap().push(e.event.clone());
    }
}

impl Events {
    fn all(&self) -> Vec<TaskEvent> {
        self.0.lock().unwrap().clone()
    }

    fn hints(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter_map(|e| match e {
                TaskEvent::SystemHint { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn plans(&self) -> usize {
        self.all()
            .iter()
            .filter(|e| matches!(e, TaskEvent::PlanUpdated { .. }))
            .count()
    }
}

fn spec(max_steps: u32) -> TaskSpec {
    TaskSpec {
        prompt: "Find the price of the shirt.".into(),
        start_url: Some("https://www.shop.test/".into()),
        limits: Limits {
            max_steps,
            max_duration: Duration::from_secs(60),
            max_cost_usd: 10.0,
        },
        policy_profile: "default".into(),
        model_profile: "scripted".into(),
    }
}

fn settings() -> ModelSettings {
    ModelSettings {
        model: "scripted".into(),
        effort: None,
        max_tokens: 1000,
        ..Default::default()
    }
}

fn fast_retries() -> RetryPolicy {
    RetryPolicy {
        attempts: 3,
        base: Duration::from_millis(1),
        max_delay: Duration::from_millis(5),
    }
}

fn deps(llm: &Arc<ScriptedProvider>, events: &Arc<Events>, options: AgentOptions) -> AgentDeps {
    AgentDeps {
        llm: llm.clone(),
        actor: settings(),
        judge: Arc::new(AcceptAll),
        human: None,
        sinks: vec![events.clone()],
        trace: None,
        control: None,
        options,
    }
}

fn plan_json(steps: &[&str]) -> Value {
    json!({
        "success_criteria": ["The answer states the price"],
        "steps": steps.iter().map(|s| json!({ "text": s, "status": "pending" })).collect::<Vec<_>>(),
    })
}

fn click(r: &str) -> Step {
    fixed(calls(vec![(
        "left_click",
        json!({ "target": { "type": "ref", "ref": r } }),
    )]))
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[tokio::test]
async fn the_planner_plans_first_and_replans_when_the_agent_loops() {
    let mut script = vec![step(|v| {
        assert!(v.task.contains("<plan>"), "{}", v.task);
        assert!(v.task.contains("Open the product page"));
        assert!(v.task.contains("The answer states the price"));
        calls(vec![(
            "left_click",
            json!({ "target": { "type": "ref", "ref": "ref_2" } }),
        )])
    })];
    // Five more identical clicks: a hint after the third, a new plan after the sixth.
    script.extend((0..5).map(|_| click("ref_2")));
    script.push(step(|v| {
        let note = v
            .notes
            .iter()
            .find(|n| n.contains("A planner made a new plan"))
            .expect("the new plan reaches the model");
        assert!(note.contains("Use the search box"), "{note}");
        answer("149.000 ₫")
    }));
    let llm = Arc::new(ScriptedProvider::new(script).with_structured(vec![
        plan_json(&["Open the product page", "Read the price"]),
        plan_json(&["Use the search box", "Read the price"]),
    ]));
    let events = Arc::new(Events::default());
    let options = AgentOptions {
        planner: Some(settings()),
        ..AgentOptions::default()
    };
    let mut browser = FakeBrowser {
        fingerprint: Some(7),
        ..FakeBrowser::default()
    };
    let result = run_task(&spec(20), &mut browser, &deps(&llm, &events, options)).await;

    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.steps, 7);
    assert_eq!(result.stats.loops_detected, 2);
    assert_eq!(result.stats.replans, 1);
    assert_eq!(events.plans(), 2);
    assert!(
        events
            .hints()
            .iter()
            .any(|h| h.contains("same target 3 times"))
    );

    let prompts = llm.structured_prompts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains("https://www.shop.test/item"));
    assert!(prompts[1].contains("<problem>"));
    assert!(prompts[1].contains("Open the product page"));
    // Planner calls run at the helper settings and are counted apart from the actor.
    let setup = &llm.setups.lock().unwrap()[0];
    assert!(setup.tools.iter().any(|t| t.name == "update_plan"));
}

#[tokio::test]
async fn without_a_planner_a_second_loop_asks_the_agent_for_a_new_plan() {
    let mut script: Vec<Step> = (0..6).map(|_| click("ref_2")).collect();
    script.push(step(|v| {
        assert!(
            v.notes
                .iter()
                .any(|n| n.contains("Make a new plan with update_plan")),
            "{:?}",
            v.notes
        );
        answer("Done.")
    }));
    let llm = Arc::new(ScriptedProvider::new(script));
    let events = Arc::new(Events::default());
    let result = run_task(
        &spec(20),
        &mut FakeBrowser::default(),
        &deps(&llm, &events, AgentOptions::default()),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.stats.replans, 1);
    // No planner: no structured calls besides the (accept-all) judge.
    assert!(llm.structured_prompts().is_empty());
}

#[tokio::test]
async fn update_plan_and_save_finding_reach_the_judge() {
    let llm = Arc::new(
        ScriptedProvider::new(vec![
            fixed(calls(vec![
                (
                    "update_plan",
                    json!({
                        "success_criteria": ["The price is in the answer"],
                        "steps": [
                            { "text": "Find the shirt", "status": "done" },
                            { "text": "Read its price", "status": "in_progress" }
                        ]
                    }),
                ),
                (
                    "save_finding",
                    json!({ "key": "price", "value": "149.000 ₫" }),
                ),
            ])),
            step(|v| {
                assert_eq!(v.results.len(), 2);
                assert_eq!(v.results[0].joined_text(), "Plan updated.");
                assert!(v.results[1].joined_text().contains("1 findings"));
                answer("The shirt costs 149.000 ₫.")
            }),
        ])
        .with_structured(vec![
            json!({ "verdict": "pass", "missing": [], "feedback": "" }),
        ]),
    );
    let events = Arc::new(Events::default());
    let mut d = deps(&llm, &events, AgentOptions::default());
    d.judge = Arc::new(LlmJudge {
        llm: llm.clone(),
        settings: settings(),
    });
    let mut browser = FakeBrowser::default();
    let result = run_task(&spec(5), &mut browser, &d).await;

    assert_eq!(result.status, TaskStatus::Succeeded);
    // The custom tools never reach the browser (only the start navigation does).
    assert_eq!(browser.calls.len(), 1);
    let plan = events
        .all()
        .into_iter()
        .find_map(|e| match e {
            TaskEvent::PlanUpdated { plan, .. } => Some(plan),
            _ => None,
        })
        .unwrap();
    assert_eq!(plan.steps[1].status, PlanStatus::InProgress);

    let judge = &llm.structured_prompts()[0];
    assert!(judge.contains("The price is in the answer"), "{judge}");
    assert!(judge.contains("price: 149.000 ₫"), "{judge}");
}

#[tokio::test]
async fn bad_custom_tool_input_is_an_error_for_the_model() {
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(calls(vec![(
            "save_finding",
            json!({ "key": "" , "value": "x" }),
        )])),
        fixed(calls(vec![("update_plan", json!({ "steps": "nope" }))])),
        step(|v| {
            assert!(v.results[0].is_error);
            answer("Done.")
        }),
    ]));
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), AgentOptions::default()),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
}

#[tokio::test]
async fn temporary_api_failures_are_retried_with_backoff() {
    let llm = Arc::new(
        ScriptedProvider::new(vec![fixed(answer("149.000 ₫"))]).with_turn_errors(vec![
            LlmError::Retryable("overloaded (529)".into()),
            LlmError::Retryable("rate limited (429)".into()),
        ]),
    );
    let events = Arc::new(Events::default());
    let options = AgentOptions {
        retry: fast_retries(),
        ..AgentOptions::default()
    };
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &events, options),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.stats.llm_retries, 2);
    assert_eq!(result.steps, 1, "retries do not use up steps");
    assert_eq!(
        events
            .hints()
            .iter()
            .filter(|h| h.contains("retrying"))
            .count(),
        2
    );
}

#[tokio::test]
async fn retries_give_up_and_other_errors_are_not_retried() {
    // More temporary failures than attempts.
    let llm = Arc::new(
        ScriptedProvider::new(vec![fixed(answer("never"))]).with_turn_errors(
            (0..4)
                .map(|_| LlmError::Retryable("overloaded".into()))
                .collect(),
        ),
    );
    let options = AgentOptions {
        retry: fast_retries(),
        ..AgentOptions::default()
    };
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), options.clone()),
    )
    .await;
    assert!(matches!(
        result.status,
        TaskStatus::Failed {
            reason: FailureKind::LlmError { .. }
        }
    ));
    assert_eq!(result.stats.llm_retries, 3);

    // A permanent error fails at once.
    let llm = Arc::new(
        ScriptedProvider::new(vec![fixed(answer("never"))])
            .with_turn_errors(vec![LlmError::Api("400 invalid_request_error".into())]),
    );
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), options),
    )
    .await;
    assert!(matches!(
        result.status,
        TaskStatus::Failed {
            reason: FailureKind::LlmError { .. }
        }
    ));
    assert_eq!(result.stats.llm_retries, 0);
}

#[tokio::test]
async fn failed_actions_get_recovery_hints_and_count_as_recovered() {
    let llm = Arc::new(ScriptedProvider::new(vec![
        click("ref_9"),
        click("ref_9"),
        step(|v| {
            assert!(
                v.notes
                    .iter()
                    .any(|n| n.contains("References went stale again")),
                "{:?}",
                v.notes
            );
            calls(vec![("read_page", json!({}))])
        }),
        fixed(answer("Done.")),
    ]));
    let mut browser = FakeBrowser {
        fail: HashMap::from([(
            "left_click".to_owned(),
            "Error: ref_9 is stale or not found. Re-read the page.".to_owned(),
        )]),
        ..FakeBrowser::default()
    };
    let result = run_task(
        &spec(10),
        &mut browser,
        &deps(&llm, &Arc::default(), AgentOptions::default()),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.stats.failures, 2);
    assert_eq!(result.stats.recovered, 2);
}

#[tokio::test]
async fn after_compaction_the_plan_and_findings_are_restated() {
    let mut compacted = calls(vec![("read_page", json!({}))]);
    compacted.compacted = true;
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(calls(vec![
            (
                "save_finding",
                json!({ "key": "price", "value": "149.000 ₫" }),
            ),
            (
                "update_plan",
                json!({ "success_criteria": ["Price found"], "steps": [{ "text": "Read the price", "status": "done" }] }),
            ),
        ])),
        fixed(compacted),
        step(|v| {
            let note = v
                .notes
                .iter()
                .find(|n| n.contains("summarized to save space"))
                .expect("a note after compaction");
            assert!(note.contains("price: 149.000 ₫"), "{note}");
            assert!(note.contains("[x] Read the price"), "{note}");
            answer("149.000 ₫")
        }),
    ]));
    let result = run_task(
        &spec(10),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), AgentOptions::default()),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.stats.compactions, 1);
}

#[tokio::test]
async fn the_context_policy_reaches_the_session() {
    let llm = Arc::new(ScriptedProvider::new(vec![fixed(answer("Done."))]));
    let options = AgentOptions {
        context: rp_agent::context::default_policy(),
        ..AgentOptions::default()
    };
    run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), options),
    )
    .await;
    let setup = &llm.setups.lock().unwrap()[0];
    let clear = setup.context.clear_tool_uses.as_ref().unwrap();
    assert!(clear.exclude_tools.iter().any(|t| t == "save_finding"));
    assert!(setup.context.compact_at_tokens.is_some());
}

#[tokio::test]
async fn site_hints_are_shown_confirmed_and_learned() {
    let store = Arc::new(HintStore::in_memory());
    store
        .learn("shop.test", "The search box is in the header.", now_ms())
        .unwrap();
    let before = store.hints_for("shop.test", now_ms())[0].confidence;

    let llm = Arc::new(
        ScriptedProvider::new(vec![step(|v| {
            assert!(v.task.contains("<site_hints domain=\"shop.test\""), "{}", v.task);
            assert!(v.task.contains("The search box is in the header."));
            answer("149.000 ₫")
        })])
        .with_structured(vec![
            plan_json(&["Search for the shirt"]),
            json!({ "hints": ["Prices are shown under the product title.", "", "<b>Sizes</b> sit in a dropdown."] }),
        ]),
    );
    let options = AgentOptions {
        planner: Some(settings()),
        memory: Some(store.clone()),
        learn_hints: true,
        ..AgentOptions::default()
    };
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), options.clone()),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.stats.hints_shown, 1);
    // The planner saw the hints too.
    assert!(llm.structured_prompts()[0].contains("The search box is in the header."));

    let hints = store.hints_for("shop.test", now_ms());
    let old = hints
        .iter()
        .find(|h| h.text == "The search box is in the header.")
        .unwrap();
    assert!(old.confidence > before, "{} > {before}", old.confidence);
    assert!(
        hints
            .iter()
            .any(|h| h.text == "Prices are shown under the product title.")
    );
    // Markup is stripped from learned hints and empty ones are skipped.
    assert!(
        hints
            .iter()
            .all(|h| !h.text.contains('<') && !h.text.is_empty())
    );
    assert_eq!(hints.len(), 3);

    // A failed run lowers the confidence of the hints it was shown.
    let llm = Arc::new(ScriptedProvider::new(vec![]).with_structured(vec![plan_json(&["Search"])]));
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), options),
    )
    .await;
    assert!(matches!(result.status, TaskStatus::Failed { .. }));
    let after = store.hints_for("shop.test", now_ms());
    let old_after = after
        .iter()
        .find(|h| h.text == "The search box is in the header.")
        .unwrap();
    assert!(old_after.confidence < old.confidence);
}

#[tokio::test]
async fn a_cancelled_or_unlearned_run_leaves_hints_alone() {
    let store = Arc::new(HintStore::in_memory());
    let llm = Arc::new(ScriptedProvider::new(vec![fixed(answer("Done."))]));
    // learn_hints is off: a success learns nothing and makes no extra call.
    let options = AgentOptions {
        memory: Some(store.clone()),
        ..AgentOptions::default()
    };
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(&llm, &Arc::default(), options),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert!(store.list().is_empty());
    assert!(llm.structured_prompts().is_empty());
}

#[tokio::test]
async fn a_sixty_step_run_stays_linear() {
    const STEPS: u32 = 60;
    let turn_cost = 0.01;
    let costly = move |mut t: rp_llm::AssistantTurn| {
        t.usage = Usage {
            input_tokens: 2_000,
            cache_read_tokens: 20_000,
            output_tokens: 150,
            cost_usd: turn_cost,
            ..Usage::default()
        };
        t
    };
    let mut script: Vec<Step> = (0..STEPS)
        .map(|i| {
            let turn = if i % 3 == 0 {
                calls(vec![("read_page", json!({}))])
            } else {
                calls(vec![(
                    "left_click",
                    json!({ "target": { "type": "ref", "ref": format!("ref_{i}") } }),
                )])
            };
            fixed(costly(turn))
        })
        .collect();
    script.push(fixed(costly(answer("Done."))));
    let llm = Arc::new(ScriptedProvider::new(script));
    let events = Arc::new(Events::default());
    let started = Instant::now();
    let mut browser = FakeBrowser::default();
    let result = run_task(
        &spec(STEPS + 1),
        &mut browser,
        &deps(&llm, &events, AgentOptions::default()),
    )
    .await;

    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.steps, STEPS + 1);
    assert_eq!(
        result.stats.loops_detected, 0,
        "varied actions are not a loop"
    );
    // Cost grows by the same amount each step: nothing is re-sent or re-counted.
    let expected = f64::from(STEPS + 1) * turn_cost;
    assert!((result.usage.cost_usd - expected).abs() < 1e-9);
    assert_eq!(
        result.usage.cache_read_tokens,
        u64::from(STEPS + 1) * 20_000
    );
    // The loop's own overhead is small.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(browser.calls.len(), STEPS as usize + 1);
}
