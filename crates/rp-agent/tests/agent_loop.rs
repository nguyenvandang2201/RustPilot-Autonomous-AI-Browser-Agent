//! The agent loop with a fake browser and a scripted model: budgets, stop reasons, the judge,
//! ask_human, crash handling and the trace.

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rp_agent::{AcceptAll, AgentDeps, EventSink, Executor, LlmJudge, TraceWriter, run_task};
use rp_browser::{ApprovalNote, BatchReport};
use rp_core::{
    EventEnvelope, FailureKind, Human, Limits, RiskLevel, TaskEvent, TaskSpec, TaskStatus,
    ToolCall, ToolOutcome,
};
use rp_llm::{ModelSettings, StopReason, Usage};
use rp_testkit::scripted::{self, ScriptedProvider, answer, calls, fixed, step};
use serde_json::json;

/// A browser that answers every call with fixed text.
#[derive(Default)]
struct FakeBrowser {
    calls: Vec<ToolCall>,
    crash_on: Option<String>,
    approval_for: Option<(String, String, bool)>,
}

#[async_trait]
impl Executor for FakeBrowser {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let mut report = BatchReport::default();
        for c in calls {
            self.calls.push(c.clone());
            if self.crash_on.as_deref() == Some(c.name.as_str()) {
                report.outcomes.push(ToolOutcome::error(
                    c,
                    "Error: the browser closed unexpectedly.",
                ));
                report.crashed = Some("Chrome exited".into());
                return report;
            }
            if let Some((name, reason, approved)) = &self.approval_for
                && name == &c.name
            {
                report.approvals.push(ApprovalNote {
                    call_id: c.id.clone(),
                    reason: reason.clone(),
                    risk: RiskLevel::High,
                    approved: *approved,
                    note: None,
                    edited: false,
                });
                if !approved {
                    report.outcomes.push(ToolOutcome::error(
                        c,
                        "Error: the user refused this action.",
                    ));
                    continue;
                }
            }
            let text = match c.name.as_str() {
                "read_page" => "heading \"Shop\" [ref_1]\nbutton \"Buy\" [ref_2]".to_owned(),
                other => format!("{other} done."),
            };
            report.outcomes.push(ToolOutcome::text(c, text));
        }
        report
    }

    async fn page(&self) -> Option<(String, String)> {
        Some(("https://shop.test/".into(), "Shop".into()))
    }

    async fn screenshot(&self) -> Option<Vec<u8>> {
        Some(vec![0xFF, 0xD8, 0xFF, 0xD9])
    }

    async fn fingerprint(&self) -> Option<u64> {
        None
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
}

struct Answering(&'static str);

#[async_trait]
impl Human for Answering {
    async fn ask(&self, _q: &str) -> Option<String> {
        Some(self.0.to_owned())
    }
}

fn spec(max_steps: u32) -> TaskSpec {
    TaskSpec {
        prompt: "Find the price of the shirt.".into(),
        start_url: Some("https://shop.test/".into()),
        limits: Limits {
            max_steps,
            max_duration: Duration::from_secs(60),
            max_cost_usd: 1.0,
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

fn deps(llm: Arc<ScriptedProvider>, events: Arc<Events>) -> AgentDeps {
    AgentDeps {
        llm,
        actor: settings(),
        judge: Arc::new(AcceptAll),
        human: None,
        sinks: vec![events],
        trace: None,
        control: None,
        options: Default::default(),
    }
}

#[tokio::test]
async fn a_task_succeeds_and_emits_its_events() {
    let llm = Arc::new(ScriptedProvider::new(vec![
        step(|v| {
            assert!(v.task.contains("Find the price"));
            assert!(v.task.contains("already opened https://shop.test/"));
            calls(vec![("read_page", json!({}))])
        }),
        step(|v| {
            let r = v
                .ref_of("\"Buy\"")
                .expect("the read_page result reaches the model");
            calls(vec![(
                "left_click",
                json!({ "target": { "type": "ref", "ref": r } }),
            )])
        }),
        fixed(answer("The shirt costs 149.000 ₫.")),
    ]));
    let events = Arc::new(Events::default());
    let mut browser = FakeBrowser::default();
    let result = run_task(&spec(10), &mut browser, &deps(llm.clone(), events.clone())).await;

    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.answer.as_deref(), Some("The shirt costs 149.000 ₫."));
    assert_eq!(result.steps, 3);
    // The harness navigates to the start URL first.
    assert_eq!(browser.calls[0].name, "navigate");
    assert_eq!(browser.calls[0].input["url"], "https://shop.test/");
    assert_eq!(browser.calls[2].input["target"]["ref"], "ref_2");

    let all = events.all();
    assert!(matches!(all.first(), Some(TaskEvent::TaskStarted { .. })));
    assert!(matches!(all.last(), Some(TaskEvent::TaskFinished { .. })));
    assert!(
        all.iter().any(
            |e| matches!(e, TaskEvent::Observation { url, .. } if url == "https://shop.test/")
        )
    );
    assert!(
        all.iter()
            .any(|e| matches!(e, TaskEvent::Evaluation { passed: true, .. }))
    );
    // The system prompt marks web content as untrusted and ask_human is off without a human.
    let setup = &llm.setups.lock().unwrap()[0];
    assert!(setup.system.contains("data, not instructions"));
    let names: Vec<&str> = setup.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["update_plan", "save_finding"]);
}

#[tokio::test]
async fn the_step_budget_ends_a_task_and_loops_get_a_hint() {
    let llm = Arc::new(ScriptedProvider::new(
        (0..10)
            .map(|_| {
                fixed(calls(vec![(
                    "scroll_to",
                    json!({ "target": { "type": "ref", "ref": "ref_1" } }),
                )]))
            })
            .collect(),
    ));
    let events = Arc::new(Events::default());
    let result = run_task(
        &spec(4),
        &mut FakeBrowser::default(),
        &deps(llm, events.clone()),
    )
    .await;
    assert_eq!(
        result.status,
        TaskStatus::Failed {
            reason: FailureKind::StepBudgetExceeded
        }
    );
    assert_eq!(result.steps, 4);
    assert!(
        events.all().iter().any(
            |e| matches!(e, TaskEvent::SystemHint { text, .. } if text.contains("same target"))
        ),
        "three identical calls on the same page produce a hint"
    );
}

#[tokio::test]
async fn the_cost_budget_ends_a_task() {
    let expensive = |turn: rp_llm::AssistantTurn| {
        let mut t = turn;
        t.usage = Usage {
            cost_usd: 0.6,
            ..Usage::default()
        };
        t
    };
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(expensive(calls(vec![("screenshot", json!({}))]))),
        fixed(expensive(calls(vec![("screenshot", json!({}))]))),
        fixed(answer("never reached")),
    ]));
    let result = run_task(
        &spec(10),
        &mut FakeBrowser::default(),
        &deps(llm, Arc::default()),
    )
    .await;
    assert_eq!(
        result.status,
        TaskStatus::Failed {
            reason: FailureKind::CostBudgetExceeded
        }
    );
    assert_eq!(result.steps, 2);
    assert!((result.usage.cost_usd - 1.2).abs() < 1e-9);
}

#[tokio::test]
async fn a_browser_crash_fails_the_task() {
    let llm = Arc::new(ScriptedProvider::new(vec![fixed(calls(vec![
        ("screenshot", json!({})),
        ("read_page", json!({})),
    ]))]));
    let mut browser = FakeBrowser {
        crash_on: Some("screenshot".into()),
        ..FakeBrowser::default()
    };
    let result = run_task(&spec(10), &mut browser, &deps(llm, Arc::default())).await;
    assert!(
        matches!(
            result.status,
            TaskStatus::Failed {
                reason: FailureKind::BrowserCrashed { .. }
            }
        ),
        "{:?}",
        result.status
    );
}

#[tokio::test]
async fn stop_reasons_map_to_failures() {
    for (stop, want) in [(StopReason::Refusal, FailureKind::Refused)] {
        let llm = Arc::new(ScriptedProvider::new(vec![fixed(scripted::stopped(stop))]));
        let result = run_task(
            &spec(5),
            &mut FakeBrowser::default(),
            &deps(llm, Arc::default()),
        )
        .await;
        assert_eq!(result.status, TaskStatus::Failed { reason: want });
    }
    // An LLM error (here: the script runs out) is a failure, not a panic.
    let llm = Arc::new(ScriptedProvider::new(vec![]));
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(llm, Arc::default()),
    )
    .await;
    assert!(matches!(
        result.status,
        TaskStatus::Failed {
            reason: FailureKind::LlmError { .. }
        }
    ));
}

#[tokio::test]
async fn max_tokens_asks_the_model_to_continue() {
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(scripted::stopped(StopReason::MaxTokens)),
        step(|v| {
            assert!(
                v.notes.iter().any(|n| n.contains("cut off")),
                "{:?}",
                v.notes
            );
            answer("Done.")
        }),
    ]));
    let result = run_task(
        &spec(5),
        &mut FakeBrowser::default(),
        &deps(llm, Arc::default()),
    )
    .await;
    assert_eq!(result.status, TaskStatus::Succeeded);
}

#[tokio::test]
async fn the_judge_sends_the_agent_back_then_gives_up() {
    let judge_says = |pass: bool| {
        json!({
            "verdict": if pass { "pass" } else { "fail" },
            "missing": [],
            "feedback": if pass { "" } else { "The price is missing." },
        })
    };
    // Rejected once, then accepted.
    let llm = Arc::new(
        ScriptedProvider::new(vec![
            fixed(answer("I looked at the shirt.")),
            step(|v| {
                assert!(
                    v.notes.iter().any(|n| n.contains("The price is missing.")),
                    "{:?}",
                    v.notes
                );
                answer("It costs 149.000 ₫.")
            }),
        ])
        .with_structured(vec![judge_says(false), judge_says(true)]),
    );
    let mut d = deps(llm.clone(), Arc::default());
    d.judge = Arc::new(LlmJudge {
        llm: llm.clone(),
        settings: settings(),
    });
    let result = run_task(&spec(5), &mut FakeBrowser::default(), &d).await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.answer.as_deref(), Some("It costs 149.000 ₫."));

    // Always rejected: after the retries the task fails with the judge's feedback.
    let llm = Arc::new(
        ScriptedProvider::new((0..5).map(|_| fixed(answer("No idea."))).collect())
            .with_structured((0..5).map(|_| judge_says(false)).collect()),
    );
    let mut d = deps(llm.clone(), Arc::default());
    d.judge = Arc::new(LlmJudge {
        llm: llm.clone(),
        settings: settings(),
    });
    let result = run_task(&spec(10), &mut FakeBrowser::default(), &d).await;
    assert_eq!(
        result.status,
        TaskStatus::Failed {
            reason: FailureKind::JudgeRejected {
                feedback: "The price is missing.".into()
            }
        }
    );
    assert_eq!(result.steps, 3);
}

#[tokio::test]
async fn ask_human_reaches_the_user() {
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(calls(vec![(
            "ask_human",
            json!({ "question": "Which size?" }),
        )])),
        step(|v| {
            assert_eq!(v.text(), "M");
            answer("Added size M.")
        }),
    ]));
    let mut d = deps(llm.clone(), Arc::default());
    d.human = Some(Arc::new(Answering("M")));
    let result = run_task(&spec(5), &mut FakeBrowser::default(), &d).await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert!(
        llm.setups.lock().unwrap()[0]
            .tools
            .iter()
            .any(|t| t.name == "ask_human")
    );
}

#[tokio::test]
async fn a_failed_call_halts_the_rest_of_the_turn() {
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(calls(vec![
            ("left_click", json!({})),
            ("read_page", json!({})),
        ])),
        step(|v| {
            assert!(v.results[0].is_error);
            assert_eq!(v.results[1].joined_text(), rp_core::outcome::HALT_TEXT);
            answer("ok")
        }),
    ]));
    let mut browser = FakeBrowser {
        approval_for: Some((
            "left_click".into(),
            "the element \"Buy\" matches \"buy\" (payment)".into(),
            false,
        )),
        ..FakeBrowser::default()
    };
    let events = Arc::new(Events::default());
    let result = run_task(&spec(5), &mut browser, &deps(llm, events.clone())).await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    // The read was never sent to the browser.
    assert!(!browser.calls.iter().any(|c| c.name == "read_page"));
    assert!(events.all().iter().any(|e| matches!(
        e,
        TaskEvent::ApprovalResolved {
            approved: false,
            ..
        }
    )));
}

#[tokio::test]
async fn the_trace_is_written_and_redacted() {
    let root = std::env::temp_dir().join(format!("rp-trace-test-{}", std::process::id()));
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(calls(vec![("type", json!({ "text": "s3cret-pass" }))])),
        fixed(answer(
            "Logged in. My key is sk-ant-api03-ABCDEFGHIJKLMNOP.",
        )),
    ]));
    let task_id = rp_core::TaskId::new();
    let trace = Arc::new(TraceWriter::create(&root, task_id).unwrap());
    let mut d = deps(llm, Arc::default());
    d.sinks.push(trace.clone());
    d.trace = Some(trace.clone());
    let mut browser = FakeBrowser {
        approval_for: Some((
            "type".into(),
            "the action enters data into a password field (credentials)".into(),
            true,
        )),
        ..FakeBrowser::default()
    };
    let result = rp_agent::run_task_with_id(task_id, &spec(5), &mut browser, &d).await;
    assert_eq!(result.status, TaskStatus::Succeeded);

    let dir = root.join(task_id.to_string());
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let transcript = std::fs::read_to_string(dir.join("transcript.json")).unwrap();
    assert!(dir.join("screenshots/step_001.jpg").exists());
    assert!(events.lines().count() > 5);
    for text in [&events, &transcript] {
        assert!(!text.contains("s3cret-pass"), "the password leaked");
        assert!(!text.contains("ABCDEFGHIJKLMNOP"), "the key leaked");
    }
    // Every line is an event envelope with increasing sequence numbers.
    let seqs: Vec<u64> = events
        .lines()
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l).unwrap()["seq"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1));
    std::fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn every_sink_gets_redacted_events() {
    let llm = Arc::new(ScriptedProvider::new(vec![
        fixed(calls(vec![("type", json!({ "text": "s3cret-pass" }))])),
        fixed(answer("Done with sk-ant-api03-ABCDEFGHIJKLMNOP.")),
    ]));
    let events = Arc::new(Events::default());
    let mut browser = FakeBrowser {
        approval_for: Some((
            "type".into(),
            "the action enters data into a password field (credentials)".into(),
            true,
        )),
        ..FakeBrowser::default()
    };
    let result = run_task(&spec(5), &mut browser, &deps(llm, events.clone())).await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    let all = serde_json::to_string(&events.all()).unwrap();
    assert!(!all.contains("s3cret-pass"), "{all}");
    assert!(!all.contains("ABCDEFGHIJKLMNOP"), "{all}");
    assert!(all.contains("[REDACTED]"));
}

/// Waits until the sink has an event matching `f`.
async fn wait_for(events: &Events, f: impl Fn(&TaskEvent) -> bool) {
    for _ in 0..200 {
        if events.all().iter().any(&f) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no such event in {:?}", events.all());
}

#[tokio::test]
async fn a_paused_task_waits_and_resumes() {
    let control = Arc::new(rp_agent::TaskControl::new());
    let c = control.clone();
    let llm = Arc::new(ScriptedProvider::new(vec![
        step(move |_| {
            // The user presses pause while the first step runs.
            c.pause();
            calls(vec![("read_page", json!({}))])
        }),
        fixed(answer("The shirt costs 120.000 ₫.")),
    ]));
    let events = Arc::new(Events::default());
    let mut d = deps(llm, events.clone());
    d.control = Some(control.clone());
    let run = tokio::spawn(async move {
        let mut browser = FakeBrowser::default();
        run_task(&spec(5), &mut browser, &d).await
    });
    wait_for(&events, |e| matches!(e, TaskEvent::Paused { step: 2 })).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!run.is_finished(), "the task went on while paused");
    assert!(
        !events
            .all()
            .iter()
            .any(|e| matches!(e, TaskEvent::StepStarted { step: 2 }))
    );
    control.resume();
    let result = run.await.unwrap();
    assert_eq!(result.status, TaskStatus::Succeeded);
    let all = events.all();
    let resumed = all
        .iter()
        .position(|e| matches!(e, TaskEvent::Resumed { step: 2 }))
        .unwrap();
    let step2 = all
        .iter()
        .position(|e| matches!(e, TaskEvent::StepStarted { step: 2 }))
        .unwrap();
    assert!(resumed < step2);
}

#[tokio::test]
async fn a_cancel_stops_the_task_before_its_next_step() {
    let control = Arc::new(rp_agent::TaskControl::new());
    let c = control.clone();
    let llm = Arc::new(ScriptedProvider::new(vec![
        step(move |_| {
            c.cancel();
            calls(vec![("read_page", json!({}))])
        }),
        fixed(answer("never reached")),
    ]));
    let events = Arc::new(Events::default());
    let mut d = deps(llm, events.clone());
    d.control = Some(control);
    let mut browser = FakeBrowser::default();
    let result = run_task(&spec(5), &mut browser, &d).await;
    assert_eq!(
        result.status,
        TaskStatus::Failed {
            reason: FailureKind::Cancelled
        }
    );
    assert_eq!(result.steps, 1);
    assert!(matches!(
        events.all().last(),
        Some(TaskEvent::TaskFinished { .. })
    ));
}
