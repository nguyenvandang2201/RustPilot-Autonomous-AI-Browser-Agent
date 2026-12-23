//! Cluster mode on a real NATS server (JetStream on). Skipped unless `RP_TEST_NATS_URL` is set,
//! e.g. `RP_TEST_NATS_URL=nats://127.0.0.1:4222` with `nats-server -js`. Each test uses a
//! namespace of its own and removes it at the end.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt as _;
use rp_agent::{AgentOptions, Checkpoint, Checkpointer, Executor};
use rp_browser::{ApprovalNote, BatchReport, LiveView, SessionFeatures, SessionOptions};
use rp_core::{
    ApprovalAnswer, ApprovalRequest, Approver, EventEnvelope, Limits, RiskLevel, TaskEvent, TaskId,
    TaskSpec, TaskStatus, ToolCall, ToolOutcome,
};
use rp_llm::{ModelSettings, SessionState};
use rp_orchestrator::dist::{
    CheckpointKey, Cluster, ClusterConfig, Job, NatsCheckpointer, Worker, WorkerConfig, WorkerMsg,
};
use rp_orchestrator::runtime::{BrowserSource, LlmChoice, LlmSource, TaskBrowser};
use rp_testkit::scripted::{RoutedProvider, Step, answer, calls, step};
use serde_json::{Value, json};

async fn cluster() -> Option<Cluster> {
    let Ok(url) = std::env::var("RP_TEST_NATS_URL") else {
        eprintln!("RP_TEST_NATS_URL is not set: skipped");
        return None;
    };
    let ns = format!(
        "t{}",
        TaskId::new().to_string().replace('-', "")[..20].to_lowercase()
    );
    let config = ClusterConfig {
        url,
        name: "rp-test".into(),
        replicas: 1,
        namespace: ns,
        ..ClusterConfig::default()
    };
    Some(Cluster::connect(&config).await.unwrap())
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
        model_profile: "default".into(),
    }
}

fn job(task_id: TaskId) -> Job {
    Job {
        task_id,
        spec: spec(),
        submitted_ms: 0,
        traceparent: None,
    }
}

#[tokio::test]
async fn a_lease_keeps_a_task_on_one_worker() {
    let Some(c) = cluster().await else { return };
    let task = TaskId::new();
    let rev = c.take_lease(task, "w1").await.unwrap().unwrap();
    assert_eq!(c.take_lease(task, "w2").await.unwrap(), None);
    assert_eq!(c.lease_holder(task).await.unwrap().as_deref(), Some("w1"));
    let rev2 = c.renew_lease(task, "w1", rev).await.unwrap();
    assert!(
        c.renew_lease(task, "w1", rev).await.is_err(),
        "an old revision no longer holds it"
    );
    c.drop_lease(task).await.unwrap();
    assert!(c.renew_lease(task, "w1", rev2).await.is_err());
    assert!(c.take_lease(task, "w2").await.unwrap().is_some());
    assert_eq!(c.lease_holder(task).await.unwrap().as_deref(), Some("w2"));
    c.remove_everything().await.unwrap();
}

#[tokio::test]
async fn a_job_given_back_comes_again_and_a_copy_is_dropped() {
    let Some(c) = cluster().await else { return };
    let task = TaskId::new();
    c.submit(&job(task)).await.unwrap();
    c.submit(&job(task)).await.unwrap();
    assert_eq!(
        c.queue_depth().await.unwrap().0,
        1,
        "the copy is not queued"
    );

    let first = c.next_job(Duration::from_secs(2)).await.unwrap().unwrap();
    assert_eq!(first.job.task_id, task);
    assert_eq!(first.attempt, 1);
    first.progress().await.unwrap();
    first.retry_later(Duration::ZERO).await.unwrap();

    let again = c.next_job(Duration::from_secs(2)).await.unwrap().unwrap();
    assert_eq!(again.job.task_id, task);
    assert_eq!(again.attempt, 2);
    again.ack().await.unwrap();
    assert!(
        c.next_job(Duration::from_millis(500))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(c.queue_depth().await.unwrap(), (0, 0));
    c.remove_everything().await.unwrap();
}

#[tokio::test]
async fn control_and_events_reach_the_other_side() {
    let Some(c) = cluster().await else { return };
    let task = TaskId::new();
    assert_eq!(c.control(task).await.unwrap(), rp_agent::ControlState::Run);
    let changes = c.watch_control(task).await.unwrap();
    let mut changes = std::pin::pin!(changes);
    c.set_control(task, rp_agent::ControlState::Pause)
        .await
        .unwrap();
    let seen = tokio::time::timeout(Duration::from_secs(5), changes.next())
        .await
        .unwrap();
    assert_eq!(seen, Some(rp_agent::ControlState::Pause));

    assert_eq!(c.last_seq(task).await.unwrap(), 0);
    assert!(!c.has_ended(task).await.unwrap());
    let env = |seq, event| EventEnvelope {
        task_id: task,
        seq,
        ts_ms: 0,
        event,
    };
    c.publish(
        task,
        &WorkerMsg::Events {
            events: vec![env(1, TaskEvent::TaskStarted { spec: spec() })],
        },
    )
    .await
    .unwrap();
    assert_eq!(c.last_seq(task).await.unwrap(), 1);
    assert!(!c.has_ended(task).await.unwrap());
    c.publish(
        task,
        &WorkerMsg::Abandoned {
            detail: "test".into(),
        },
    )
    .await
    .unwrap();
    assert!(c.has_ended(task).await.unwrap());

    let messages = c.worker_messages().await.unwrap();
    let mut messages = std::pin::pin!(messages);
    let a = messages.next().await.unwrap().unwrap();
    assert!(matches!(a.msg, WorkerMsg::Events { .. }));
    a.ack().await.unwrap();
    let b = messages.next().await.unwrap().unwrap();
    assert_eq!(b.task, task);
    assert!(matches!(b.msg, WorkerMsg::Abandoned { .. }));
    b.ack().await.unwrap();
    c.remove_everything().await.unwrap();
}

fn checkpoint(task: TaskId, messages: usize) -> Checkpoint {
    Checkpoint {
        version: rp_agent::CHECKPOINT_VERSION,
        task_id: task,
        spec: spec(),
        step: 2,
        seq: 7,
        usage: rp_llm::Usage::default(),
        stats: rp_agent::RunStats::default(),
        elapsed_ms: 1200,
        plan: rp_core::Plan::default(),
        memory: rp_memory::WorkingMemory::default(),
        observations: vec!["Cart".into()],
        page_url: "https://shop.test/cart".into(),
        judge_retries: 0,
        loops: 0,
        answer: None,
        hint_domain: None,
        pending: Vec::new(),
        session: SessionState {
            provider: "scripted".into(),
            head: json!({ "turn": messages }),
            messages: (0..messages)
                .map(|i| json!({ "role": "user", "content": format!("message {i}") }))
                .collect(),
        },
        browser: Some(json!({ "tabs": ["https://shop.test/cart"] })),
    }
}

#[tokio::test]
async fn a_checkpoint_is_sealed_and_saved_in_parts() {
    let Some(c) = cluster().await else { return };
    let task = TaskId::new();
    let key = CheckpointKey::from_base64("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=").unwrap();
    let other = CheckpointKey::from_base64("ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=").unwrap();

    let (none, saver) = NatsCheckpointer::load(c.clone(), task, Some(key.clone()))
        .await
        .unwrap();
    assert!(none.is_none());
    saver.save(&checkpoint(task, 3)).await.unwrap();
    saver.save(&checkpoint(task, 5)).await.unwrap();

    let (back, again) = NatsCheckpointer::load(c.clone(), task, Some(key.clone()))
        .await
        .unwrap();
    assert_eq!(back, Some(checkpoint(task, 5)));
    // It goes on from what is stored.
    again.save(&checkpoint(task, 8)).await.unwrap();
    let (back, _) = NatsCheckpointer::load(c.clone(), task, Some(key.clone()))
        .await
        .unwrap();
    assert_eq!(back, Some(checkpoint(task, 8)));

    assert!(
        NatsCheckpointer::load(c.clone(), task, Some(other))
            .await
            .is_err(),
        "another key cannot open it"
    );
    assert!(
        NatsCheckpointer::load(c.clone(), task, None).await.is_err(),
        "nor no key"
    );

    again.delete().await.unwrap();
    let (gone, _) = NatsCheckpointer::load(c.clone(), task, Some(key))
        .await
        .unwrap();
    assert!(gone.is_none());
    c.remove_everything().await.unwrap();
}

// ---- workers ----------------------------------------------------------------------------

/// Navigate, click (asks for approval), answer. After a resume the model hears the click
/// was interrupted and clicks again.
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
            if v.text().contains("may or may not have taken effect") {
                calls(vec![("left_click", json!({ "ref": "ref_2" }))])
            } else {
                answer("Ordered.")
            }
        }),
        step(|_| answer("Ordered.")),
    ]
}

struct Models(Arc<RoutedProvider>);

impl LlmSource for Models {
    fn choose(&self, _profile: &str) -> Result<LlmChoice, String> {
        Ok(LlmChoice {
            provider: Arc::clone(&self.0) as Arc<dyn rp_llm::LlmProvider>,
            actor: ModelSettings {
                model: "scripted".into(),
                effort: None,
                max_tokens: 1000,
                ..Default::default()
            },
            judge: None,
            features: SessionFeatures::default(),
            options: AgentOptions::default(),
        })
    }
}

#[derive(Default, Clone)]
struct Seen {
    calls: Arc<Mutex<Vec<String>>>,
    restored: Arc<Mutex<Option<Value>>>,
}

/// A browser whose click asks for approval, or hangs (the worker is stopped during it).
struct FakeBrowser {
    hang_on_click: bool,
    approver: Arc<dyn Approver>,
    seen: Seen,
}

#[async_trait]
impl Executor for FakeBrowser {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        let mut report = BatchReport::default();
        for c in calls {
            self.seen.calls.lock().unwrap().push(c.name.clone());
            if c.name == "left_click" {
                if self.hang_on_click {
                    std::future::pending::<()>().await;
                }
                let request = ApprovalRequest {
                    call_id: c.id.clone(),
                    action: c.name.clone(),
                    summary: "left_click on \"Order\"".into(),
                    reason: "the action submits an order".into(),
                    risk: RiskLevel::High,
                    page_url: "https://shop.test/cart".into(),
                    value: None,
                    screenshot: Some(vec![0xff, 0xd8, 0xff]),
                };
                let a = self.approver.approve(&request).await;
                report.approvals.push(ApprovalNote {
                    call_id: c.id.clone(),
                    reason: request.reason,
                    risk: RiskLevel::High,
                    approved: a.approved,
                    note: a.note,
                    edited: false,
                });
                if !a.approved {
                    report
                        .outcomes
                        .push(ToolOutcome::text(c, "Refused by the user."));
                    continue;
                }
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
        Some(json!({ "tabs": ["https://shop.test/cart"] }))
    }

    async fn restore_state(&mut self, state: &Value) -> Result<(), String> {
        *self.seen.restored.lock().unwrap() = Some(state.clone());
        Ok(())
    }
}

#[async_trait]
impl TaskBrowser for FakeBrowser {
    async fn live_view(&mut self) -> Option<LiveView> {
        None
    }

    async fn close(self: Box<Self>) {}
}

struct Browsers {
    hang_on_click: bool,
    seen: Seen,
}

#[async_trait]
impl BrowserSource for Browsers {
    async fn open(&self, opts: SessionOptions) -> Result<Box<dyn TaskBrowser>, String> {
        Ok(Box::new(FakeBrowser {
            hang_on_click: self.hang_on_click,
            approver: opts.approver,
            seen: self.seen.clone(),
        }))
    }
}

fn worker(
    c: &Cluster,
    id: &str,
    llm: &Arc<RoutedProvider>,
    browsers: Browsers,
    runs: &std::path::Path,
) -> Arc<Worker> {
    Worker::new(
        c.clone(),
        Arc::new(Models(Arc::clone(llm))),
        Arc::new(browsers),
        WorkerConfig {
            id: id.into(),
            slots: 2,
            runs_dir: runs.join(id),
            approval_timeout: Duration::from_secs(5),
            max_attempts: 3,
            checkpoint_key: Some(
                CheckpointKey::from_base64("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=").unwrap(),
            ),
            secrets: None,
            version: "test".into(),
        },
    )
}

/// Answers every approval with yes, and counts them.
fn approve_all(c: &Cluster) -> Arc<Mutex<Vec<ApprovalRequest>>> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let c = c.clone();
    let log = Arc::clone(&asked);
    tokio::spawn(async move {
        let calls = c.approval_calls().await.unwrap();
        let mut calls = std::pin::pin!(calls);
        while let Some(call) = calls.next().await {
            log.lock().unwrap().push(call.request.clone());
            let _ = c
                .answer(
                    call,
                    ApprovalAnswer {
                        approved: true,
                        value: None,
                        note: None,
                    },
                )
                .await;
        }
    });
    asked
}

/// The events of a task as the coordinator gets them, until it finishes.
async fn events_until_finished(c: &Cluster, task: TaskId) -> Vec<EventEnvelope> {
    let messages = c.worker_messages().await.unwrap();
    let mut messages = std::pin::pin!(messages);
    let mut out = Vec::new();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(30), messages.next())
            .await
            .expect("the task finishes")
            .unwrap()
            .unwrap();
        m.ack().await.unwrap();
        assert_eq!(m.task, task);
        match m.msg {
            WorkerMsg::Events { events } => {
                let done = events
                    .iter()
                    .any(|e| matches!(e.event, TaskEvent::TaskFinished { .. }));
                out.extend(events);
                if done {
                    return out;
                }
            }
            WorkerMsg::Screenshot { .. } => {}
            WorkerMsg::Abandoned { detail } => panic!("given up: {detail}"),
        }
    }
}

fn status(events: &[EventEnvelope]) -> TaskStatus {
    events
        .iter()
        .find_map(|e| match &e.event {
            TaskEvent::TaskFinished { status, .. } => Some(status.clone()),
            _ => None,
        })
        .unwrap()
}

fn assert_numbered(events: &[EventEnvelope]) {
    let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
    let want: Vec<u64> = (1..=u64::try_from(seqs.len()).unwrap()).collect();
    assert_eq!(seqs, want, "events are numbered 1, 2, 3, … across workers");
}

#[tokio::test]
async fn a_worker_runs_a_task_and_sends_everything_back() {
    let Some(c) = cluster().await else { return };
    let runs = tempfile::tempdir().unwrap();
    let llm = Arc::new(RoutedProvider::new(|_| script()));
    let asked = approve_all(&c);
    let seen = Seen::default();
    let w = worker(
        &c,
        "w1",
        &llm,
        Browsers {
            hang_on_click: false,
            seen: seen.clone(),
        },
        runs.path(),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(w.run(
        async {
            let _ = stopped.await;
        },
        Duration::from_secs(5),
    ));

    let task = TaskId::new();
    c.submit(&job(task)).await.unwrap();
    let events = events_until_finished(&c, task).await;
    assert_eq!(status(&events), TaskStatus::Succeeded, "{events:#?}");
    assert_numbered(&events);
    assert_eq!(*seen.calls.lock().unwrap(), ["navigate", "left_click"]);
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "the click was asked for once");
    assert_eq!(
        asked[0].screenshot.as_deref(),
        Some(&[0xff, 0xd8, 0xff][..])
    );
    let workers = c.workers().await.unwrap();
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].id, "w1");

    // Once the job is acknowledged nothing of the task is left.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(c.lease_holder(task).await.unwrap(), None);
    let (cp, _) = NatsCheckpointer::load(c.clone(), task, None).await.unwrap();
    assert!(cp.is_none(), "the checkpoint is removed");
    assert_eq!(c.queue_depth().await.unwrap(), (0, 0));
    assert!(!runs.path().join("w1").join(task.to_string()).exists());

    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
    assert!(c.workers().await.unwrap().is_empty(), "it said goodbye");
    c.remove_everything().await.unwrap();
}

#[tokio::test]
async fn a_drained_worker_hands_its_task_to_another() {
    let Some(c) = cluster().await else { return };
    let runs = tempfile::tempdir().unwrap();
    let llm = Arc::new(RoutedProvider::new(|_| script()));
    let asked = approve_all(&c);
    let key = CheckpointKey::from_base64("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=").unwrap();

    // Worker 1 is drained while the click hangs.
    let first = Seen::default();
    let w1 = worker(
        &c,
        "w1",
        &llm,
        Browsers {
            hang_on_click: true,
            seen: first.clone(),
        },
        runs.path(),
    );
    let (stop1, stopped1) = tokio::sync::oneshot::channel::<()>();
    let run1 = tokio::spawn(w1.run(
        async {
            let _ = stopped1.await;
        },
        Duration::ZERO,
    ));
    let task = TaskId::new();
    c.submit(&job(task)).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (cp, _) = NatsCheckpointer::load(c.clone(), task, Some(key.clone()))
            .await
            .unwrap();
        if cp.is_some_and(|cp| cp.pending.iter().any(|p| p.name == "left_click")) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "worker 1 reaches the click"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    stop1.send(()).unwrap();
    run1.await.unwrap().unwrap();
    assert_eq!(
        c.lease_holder(task).await.unwrap(),
        None,
        "the task is free"
    );

    // Worker 2 goes on from the checkpoint.
    let second = Seen::default();
    let w2 = worker(
        &c,
        "w2",
        &llm,
        Browsers {
            hang_on_click: false,
            seen: second.clone(),
        },
        runs.path(),
    );
    let (stop2, stopped2) = tokio::sync::oneshot::channel::<()>();
    let run2 = tokio::spawn(w2.run(
        async {
            let _ = stopped2.await;
        },
        Duration::from_secs(5),
    ));
    let events = events_until_finished(&c, task).await;
    assert_eq!(status(&events), TaskStatus::Succeeded, "{events:#?}");
    assert_numbered(&events);
    let started = events
        .iter()
        .filter(|e| matches!(e.event, TaskEvent::TaskStarted { .. }))
        .count();
    assert_eq!(started, 1, "the task started once");
    let resumed = llm.resumed.lock().unwrap().clone();
    assert_eq!(resumed.len(), 1, "the conversation went on once");
    assert!(resumed[0].contains(&spec().prompt));
    assert_eq!(
        second.restored.lock().unwrap().as_ref().unwrap()["tabs"][0],
        "https://shop.test/cart",
        "the browser was brought back"
    );
    assert_eq!(*second.calls.lock().unwrap(), ["left_click"]);
    assert_eq!(
        asked.lock().unwrap().len(),
        1,
        "asked again, once, on worker 2"
    );

    stop2.send(()).unwrap();
    run2.await.unwrap().unwrap();
    c.remove_everything().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_asked_while_no_coordinator_is_up_waits_for_one() {
    let Some(c) = cluster().await else { return };
    let task = TaskId::new();
    let request = ApprovalRequest {
        call_id: "call_1".into(),
        action: "left_click".into(),
        summary: "left_click on \"Order\"".into(),
        reason: "the action submits an order".into(),
        risk: RiskLevel::High,
        page_url: "https://shop.test/cart".into(),
        value: None,
        screenshot: None,
    };
    let asking = {
        let c = c.clone();
        tokio::spawn(async move {
            c.ask_approval(task, &request, Duration::from_secs(20))
                .await
        })
    };
    // The coordinator comes up three seconds later.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!asking.is_finished(), "the worker is still waiting");
    let asked = approve_all(&c);
    let answer = asking.await.unwrap().unwrap();
    assert!(answer.approved);
    assert_eq!(asked.lock().unwrap().len(), 1);
    c.remove_everything().await.unwrap();
}
