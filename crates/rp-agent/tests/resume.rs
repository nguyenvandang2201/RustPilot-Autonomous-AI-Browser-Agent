//! Phase 6: a run stopped in the middle of an action goes on from its last checkpoint in a new
//! browser, and the interrupted action is neither lost nor repeated without asking.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rp_agent::{
    AcceptAll, AgentDeps, AgentOptions, Checkpoint, Checkpointer, EventSink, Executor, resume_task,
    run_task_with_id,
};
use rp_browser::{ApprovalNote, BatchReport};
use rp_core::{
    EventEnvelope, Limits, RiskLevel, TaskEvent, TaskId, TaskSpec, TaskStatus, ToolCall,
    ToolOutcome,
};
use rp_llm::ModelSettings;
use rp_testkit::scripted::{RoutedProvider, Step, answer, calls, step};
use serde_json::{Value, json};

/// A browser whose `click` never returns when `hang_on_click` (the worker dies during it),
/// and that asks for approval of `click` when `approve_click`.
#[derive(Default)]
struct Browser {
    hang_on_click: bool,
    approve_click: bool,
    calls: Arc<Mutex<Vec<String>>>,
    restored: Arc<Mutex<Option<Value>>>,
}

#[async_trait]
impl Executor for Browser {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let mut report = BatchReport::default();
        for c in calls {
            self.calls.lock().unwrap().push(c.name.clone());
            if c.name == "left_click" && self.hang_on_click {
                std::future::pending::<()>().await;
            }
            if c.name == "left_click" && self.approve_click {
                report.approvals.push(ApprovalNote {
                    call_id: c.id.clone(),
                    reason: "the action submits an order".into(),
                    risk: RiskLevel::High,
                    approved: true,
                    note: None,
                    edited: false,
                });
            }
            report
                .outcomes
                .push(ToolOutcome::text(c, format!("{} done.", c.name)));
        }
        report
    }

    async fn page(&self) -> Option<(String, String)> {
        Some(("https://shop.test/cart".into(), "Cart".into()))
    }

    async fn screenshot(&self) -> Option<Vec<u8>> {
        None
    }

    async fn fingerprint(&self) -> Option<u64> {
        None
    }

    async fn export_state(&self) -> Option<Value> {
        Some(json!({ "tabs": ["https://shop.test/cart"], "cookies": [{ "name": "sid" }] }))
    }

    async fn restore_state(&mut self, state: &Value) -> Result<(), String> {
        *self.restored.lock().unwrap() = Some(state.clone());
        Ok(())
    }
}

#[derive(Default)]
struct Saved(Mutex<Vec<Checkpoint>>);

#[async_trait]
impl Checkpointer for Saved {
    async fn save(&self, c: &Checkpoint) -> Result<(), String> {
        // Through JSON, as a store would keep it.
        let json = serde_json::to_string(c).map_err(|e| e.to_string())?;
        self.0
            .lock()
            .unwrap()
            .push(serde_json::from_str(&json).unwrap());
        Ok(())
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<EventEnvelope>>);

impl EventSink for Events {
    fn emit(&self, e: &EventEnvelope) {
        self.0.lock().unwrap().push(e.clone());
    }
}

fn spec() -> TaskSpec {
    TaskSpec {
        prompt: "Put the shirt in the cart and order it.".into(),
        start_url: None,
        limits: Limits {
            max_steps: 10,
            max_duration: Duration::from_secs(60),
            max_cost_usd: 1.0,
        },
        policy_profile: "default".into(),
        model_profile: "scripted".into(),
    }
}

/// Navigate, click (interrupted the first time), click again after the resume, answer.
fn script() -> Vec<Step> {
    vec![
        step(|_| {
            calls(vec![(
                "navigate",
                json!({ "url": "https://shop.test/cart" }),
            )])
        }),
        step(|_| calls(vec![("left_click", json!({ "ref": "ref_2" }))])),
        step(|v| {
            assert!(
                v.text().contains("may or may not have taken effect"),
                "the model hears the click was interrupted: {}",
                v.text()
            );
            assert!(
                v.notes
                    .iter()
                    .any(|n| n.contains("moved to another worker"))
            );
            calls(vec![("left_click", json!({ "ref": "ref_2" }))])
        }),
        step(|_| answer("Ordered.")),
    ]
}

fn deps(llm: Arc<RoutedProvider>, events: Arc<Events>, saved: Option<Arc<Saved>>) -> AgentDeps {
    AgentDeps {
        llm,
        actor: ModelSettings {
            model: "scripted".into(),
            effort: None,
            max_tokens: 1000,
            ..Default::default()
        },
        judge: Arc::new(AcceptAll),
        human: None,
        sinks: vec![events],
        trace: None,
        control: None,
        options: AgentOptions {
            checkpointer: saved.map(|s| s as Arc<dyn Checkpointer>),
            ..AgentOptions::default()
        },
    }
}

#[tokio::test]
async fn a_run_stopped_during_an_action_goes_on_elsewhere() {
    let llm = Arc::new(RoutedProvider::new(|_| script()));
    let id = TaskId::new();

    // Worker 1 dies while the click runs.
    let saved = Arc::new(Saved::default());
    let first_events = Arc::new(Events::default());
    let mut b1 = Browser {
        hang_on_click: true,
        ..Browser::default()
    };
    let d1 = deps(
        Arc::clone(&llm),
        Arc::clone(&first_events),
        Some(Arc::clone(&saved)),
    );
    let stopped = tokio::time::timeout(
        Duration::from_millis(300),
        run_task_with_id(id, &spec(), &mut b1, &d1),
    )
    .await;
    assert!(stopped.is_err(), "the first run never finishes");
    drop(b1);

    let cp = saved.0.lock().unwrap().last().cloned().unwrap();
    assert_eq!(cp.task_id, id);
    assert_eq!(cp.step, 2);
    assert_eq!(cp.pending.len(), 1, "the click was running");
    assert_eq!(cp.pending[0].name, "left_click");
    assert_eq!(
        cp.browser.as_ref().unwrap()["tabs"][0],
        "https://shop.test/cart"
    );
    assert_eq!(
        first_events.0.lock().unwrap().last().unwrap().seq,
        cp.seq,
        "a browser call is logged once it returns"
    );
    // As if the stopped worker had sent three more events, which the store has.
    let last_seq = cp.seq + 3;

    // Worker 2 goes on, with a browser that asks before clicking.
    let events = Arc::new(Events::default());
    let b2_calls = Arc::default();
    let restored = Arc::default();
    let mut b2 = Browser {
        approve_click: true,
        calls: Arc::clone(&b2_calls),
        restored: Arc::clone(&restored),
        ..Browser::default()
    };
    let d2 = deps(
        Arc::clone(&llm),
        Arc::clone(&events),
        Some(Arc::new(Saved::default())),
    );
    let result = resume_task(cp.clone(), last_seq, &mut b2, &d2).await;

    assert_eq!(result.status, TaskStatus::Succeeded);
    assert_eq!(result.answer.as_deref(), Some("Ordered."));
    assert_eq!(result.steps, 4, "the steps go on from the checkpoint");
    assert_eq!(*restored.lock().unwrap(), cp.browser);
    assert_eq!(
        *b2_calls.lock().unwrap(),
        ["left_click"],
        "clicked once, after asking"
    );
    assert_eq!(
        *llm.resumed.lock().unwrap(),
        [cp.session.head["setup"]["task"].as_str().unwrap()]
    );

    let all = events.0.lock().unwrap().clone();
    assert_eq!(
        all[0].seq,
        last_seq + 1,
        "numbered after the events already sent"
    );
    assert!(all.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    assert!(
        !all.iter()
            .any(|e| matches!(e.event, TaskEvent::TaskStarted { .. }))
    );
    assert!(all.iter().any(|e| matches!(
        &e.event,
        TaskEvent::ActionExecuted { is_error: true, summary, .. } if summary.contains("Interrupted")
    )));
    assert!(
        all.iter()
            .any(|e| matches!(e.event, TaskEvent::ApprovalRequested { .. })),
        "the click is approved again: approvals are never kept"
    );
}

/// A provider that cannot resume ends the task as interrupted, not as a crash.
#[tokio::test]
async fn a_conversation_that_cannot_be_resumed_ends_the_task() {
    struct NoResume;

    #[async_trait]
    impl rp_llm::LlmProvider for NoResume {
        fn name(&self) -> &str {
            "none"
        }
        fn start(
            &self,
            _: rp_llm::SessionSetup,
        ) -> Result<Box<dyn rp_llm::LlmSession>, rp_llm::LlmError> {
            Err(rp_llm::LlmError::Config("no".into()))
        }
        async fn structured(
            &self,
            _: rp_llm::StructuredRequest,
        ) -> Result<(Value, rp_llm::Usage), rp_llm::LlmError> {
            Err(rp_llm::LlmError::Config("no".into()))
        }
    }

    let cp: Checkpoint = serde_json::from_value(json!({
        "version": 1, "task_id": TaskId::new(), "spec": spec(), "step": 3, "seq": 9,
        "usage": rp_llm::Usage::default(), "stats": {}, "elapsed_ms": 10,
        "plan": rp_core::Plan::default(), "memory": { "findings": [] }, "observations": [],
        "page_url": "", "judge_retries": 0, "loops": 0, "answer": null, "hint_domain": null,
        "pending": [], "session": { "provider": "anthropic", "head": {}, "messages": [] },
        "browser": null
    }))
    .unwrap();
    let mut d = deps(
        Arc::new(RoutedProvider::new(|_| vec![])),
        Arc::new(Events::default()),
        None,
    );
    d.llm = Arc::new(NoResume);
    let result = resume_task(cp, 0, &mut Browser::default(), &d).await;
    assert!(matches!(
        result.status,
        TaskStatus::Failed {
            reason: rp_core::FailureKind::Interrupted { .. }
        }
    ));
    assert_eq!(result.steps, 3);
}
