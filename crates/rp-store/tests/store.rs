//! The store: tasks, events, the step projection, artifacts.
//!
//! Tests that use `store()` run on an in-memory SQLite database, or on a fresh PostgreSQL
//! database of the server at `RP_TEST_PG_URL` when it is set, e.g.
//! `RP_TEST_PG_URL=postgres://rp:rp@127.0.0.1/postgres`. The S3 test runs when
//! `RP_TEST_S3_ENDPOINT` (with `RP_TEST_S3_ACCESS_KEY`, `RP_TEST_S3_SECRET_KEY`) is set.

// Test helpers may unwrap like the tests themselves (clippy.toml only covers #[test] fns).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Instant;

use proptest::prelude::*;
use rp_core::{EventEnvelope, FailureKind, Limits, TaskEvent, TaskId, TaskSpec, TaskStatus};
use rp_protocol::TaskState;
use rp_store::{Backend, Blobs as _, LocalBlobs, S3Blobs, S3Config, Store};
use serde_json::json;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("rp-store-{name}-{}", TaskId::new()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A new, empty database on the PostgreSQL server of `RP_TEST_PG_URL`, if set.
async fn pg_url() -> Option<String> {
    use sqlx::Connection as _;
    let admin = std::env::var("RP_TEST_PG_URL").ok()?;
    sqlx::any::install_default_drivers();
    let name = format!("rp_test_{}", uuid::Uuid::now_v7().simple());
    let mut c = sqlx::AnyConnection::connect(&admin).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut c)
        .await
        .unwrap();
    c.close().await.unwrap();
    let (server, _) = admin.rsplit_once('/').unwrap();
    Some(format!("{server}/{name}"))
}

async fn store() -> (Store, std::path::PathBuf) {
    let dir = temp_dir("mem");
    let s = match pg_url().await {
        Some(url) => Store::connect(
            &url,
            Arc::new(LocalBlobs::new(dir.join("artifacts")).unwrap()),
        )
        .await
        .unwrap(),
        None => Store::open_in_memory(dir.join("artifacts")).await.unwrap(),
    };
    (s, dir)
}

fn spec(prompt: &str) -> TaskSpec {
    TaskSpec {
        prompt: prompt.into(),
        start_url: None,
        limits: Limits::default(),
        policy_profile: "default".into(),
        model_profile: "default".into(),
    }
}

fn env(task: TaskId, seq: u64, event: TaskEvent) -> EventEnvelope {
    EventEnvelope {
        task_id: task,
        seq,
        ts_ms: 1_000 + seq,
        event,
    }
}

fn run_events(task: TaskId) -> Vec<EventEnvelope> {
    let events = vec![
        TaskEvent::TaskStarted { spec: spec("p") },
        TaskEvent::StepStarted { step: 1 },
        TaskEvent::LlmUsage {
            step: 1,
            input: 100,
            cache_read: 0,
            cache_write: 0,
            output: 10,
            cost_usd: 0.5,
        },
        TaskEvent::ActionProposed {
            step: 1,
            call_id: "c1".into(),
            name: "read_page".into(),
            input: json!({}),
        },
        TaskEvent::ActionExecuted {
            step: 1,
            call_id: "c1".into(),
            is_error: false,
            summary: "heading".into(),
            duration_ms: 5,
        },
        TaskEvent::Observation {
            step: 1,
            url: "https://shop.test/".into(),
            title: "Shop".into(),
            screenshot: Some("screenshots/step_001.jpg".into()),
        },
        TaskEvent::Paused { step: 2 },
        TaskEvent::Resumed { step: 2 },
        TaskEvent::StepStarted { step: 2 },
        TaskEvent::LlmUsage {
            step: 2,
            input: 50,
            cache_read: 0,
            cache_write: 0,
            output: 5,
            cost_usd: 0.25,
        },
        TaskEvent::TaskFinished {
            status: TaskStatus::Succeeded,
            answer: Some("120.000 ₫".into()),
            steps: 2,
            cost_usd: 0.75,
        },
    ];
    events
        .into_iter()
        .enumerate()
        .map(|(i, e)| env(task, i as u64 + 1, e))
        .collect()
}

#[tokio::test]
async fn a_run_is_stored_and_projected() {
    let (s, _dir) = store().await;
    let id = TaskId::new();
    s.create_task(id, &spec("Tìm giá áo"), 1).await.unwrap();
    assert_eq!(
        s.task(id).await.unwrap().unwrap().0.state,
        TaskState::Queued
    );

    let events = run_events(id);
    // Written in two batches, one event twice: duplicates are ignored.
    s.append_events(&events[..7]).await.unwrap();
    assert_eq!(
        s.task(id).await.unwrap().unwrap().0.state,
        TaskState::Paused
    );
    s.append_events(&events[6..]).await.unwrap();

    let (t, spec_back, last_seq) = s.task(id).await.unwrap().unwrap();
    assert_eq!(spec_back.prompt, "Tìm giá áo");
    assert_eq!(t.state, TaskState::Succeeded);
    assert_eq!(t.answer.as_deref(), Some("120.000 ₫"));
    assert_eq!((t.steps, t.tokens_in, t.tokens_out), (2, 150, 15));
    assert!((t.cost_usd - 0.75).abs() < 1e-9);
    assert_eq!(t.started_ms, Some(1_001));
    assert_eq!(last_seq, events.len() as u64);

    let steps = s.steps(id).await.unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].url.as_deref(), Some("https://shop.test/"));
    assert_eq!(steps[0].actions[0].is_error, Some(false));
    assert!(steps[0].screenshot);

    let all = s.events(id, 0, 1000).await.unwrap();
    assert_eq!(all, events);
    let tail = s.events(id, 9, 1000).await.unwrap();
    assert_eq!(tail.iter().map(|e| e.seq).collect::<Vec<_>>(), [10, 11]);
}

#[tokio::test]
async fn cancelled_and_interrupted_tasks_end_up_final() {
    let (s, _dir) = store().await;
    let a = TaskId::new();
    let b = TaskId::new();
    s.create_task(a, &spec("a"), 1).await.unwrap();
    s.create_task(b, &spec("b"), 2).await.unwrap();
    s.append_events(&[env(
        a,
        1,
        TaskEvent::TaskFinished {
            status: TaskStatus::Failed {
                reason: FailureKind::Cancelled,
            },
            answer: None,
            steps: 0,
            cost_usd: 0.0,
        },
    )])
    .await
    .unwrap();
    assert_eq!(
        s.task(a).await.unwrap().unwrap().0.state,
        TaskState::Cancelled
    );

    let failed = s.fail_unfinished("the server restarted", 9).await.unwrap();
    assert_eq!(failed, [b]);
    let t = s.task(b).await.unwrap().unwrap().0;
    assert_eq!(t.state, TaskState::Failed);
    assert_eq!(t.finished_ms, Some(9));
    assert!(matches!(t.failure, Some(FailureKind::Interrupted { .. })));
}

#[tokio::test]
async fn lists_page_and_filter() {
    let (s, _dir) = store().await;
    let mut ids = Vec::new();
    for i in 0..7 {
        let id = TaskId::new();
        s.create_task(id, &spec(&format!("Task {i} shop")), i)
            .await
            .unwrap();
        ids.push(id);
    }
    s.append_events(&[env(ids[3], 1, TaskEvent::TaskStarted { spec: spec("x") })])
        .await
        .unwrap();

    let p1 = s.list_tasks(None, None, None, 3).await.unwrap();
    assert_eq!(p1.tasks[0].id, ids[6], "newest first");
    let p2 = s
        .list_tasks(None, None, p1.next_cursor.as_deref(), 3)
        .await
        .unwrap();
    let p3 = s
        .list_tasks(None, None, p2.next_cursor.as_deref(), 3)
        .await
        .unwrap();
    assert_eq!(p3.tasks.len(), 1);
    assert!(p3.next_cursor.is_none());

    let running = s
        .list_tasks(Some(TaskState::Running), None, None, 10)
        .await
        .unwrap();
    assert_eq!(running.tasks.len(), 1);
    let found = s.list_tasks(None, Some("TASK 5"), None, 10).await.unwrap();
    assert_eq!(found.tasks.len(), 1);
    assert_eq!(s.count_by_state().await.unwrap()["queued"], 6);
}

#[tokio::test]
async fn artifacts_are_content_addressed_and_survive_a_restart() {
    let dir = temp_dir("file");
    let id = TaskId::new();
    let jpeg = b"\xFF\xD8fake jpeg\xFF\xD9";
    let artifact = {
        let s = Store::open(&dir).await.unwrap();
        s.create_task(id, &spec("p"), 1).await.unwrap();
        let a1 = s
            .put_artifact(Some(id), "screenshot", "image/jpeg", jpeg)
            .await
            .unwrap();
        let a2 = s
            .put_artifact(Some(id), "screenshot", "image/jpeg", jpeg)
            .await
            .unwrap();
        assert_ne!(a1, a2);
        let (f1, f2) = (
            s.artifact(&a1).await.unwrap().unwrap(),
            s.artifact(&a2).await.unwrap().unwrap(),
        );
        assert_eq!(f1.key, f2.key, "the same bytes are stored once");
        s.set_screenshot(id, 1, &a1).await.unwrap();
        s.append_events(&run_events(id)).await.unwrap();
        s.close().await;
        a1
    };
    // A new process sees the task, its steps and the file.
    let s = Store::open(&dir).await.unwrap();
    assert_eq!(
        s.task(id).await.unwrap().unwrap().0.state,
        TaskState::Succeeded
    );
    let shot = s.screenshot(id, 1).await.unwrap().unwrap();
    assert_eq!(shot.id, artifact);
    assert_eq!(s.read_artifact(&shot).await.unwrap(), jpeg);
    assert_eq!(s.steps(id).await.unwrap()[0].title.as_deref(), Some("Shop"));
    assert!(s.artifact("../../etc/passwd").await.unwrap().is_none());
    s.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Plan, Phase 3: screenshots are deleted per task and after the retention period.
#[tokio::test]
async fn screenshots_can_be_deleted_per_task_and_by_age() {
    let (s, dir) = store().await;
    let (a, b) = (TaskId::new(), TaskId::new());
    s.create_task(a, &spec("a"), 1).await.unwrap();
    s.create_task(b, &spec("b"), 1).await.unwrap();
    let shared = b"\xFF\xD8same\xFF\xD9";
    let a1 = s
        .put_artifact(Some(a), "screenshot", "image/jpeg", shared)
        .await
        .unwrap();
    let b1 = s
        .put_artifact(Some(b), "screenshot", "image/jpeg", shared)
        .await
        .unwrap();
    let b2 = s
        .put_artifact(
            Some(b),
            "screenshot",
            "image/jpeg",
            b"\xFF\xD8other\xFF\xD9",
        )
        .await
        .unwrap();
    s.set_screenshot(a, 1, &a1).await.unwrap();
    s.set_screenshot(b, 1, &b1).await.unwrap();
    s.set_screenshot(b, 2, &b2).await.unwrap();
    let shared = s.artifact(&a1).await.unwrap().unwrap().key;

    assert_eq!(s.delete_screenshots(Some(a), None).await.unwrap(), 1);
    assert!(s.screenshot(a, 1).await.unwrap().is_none());
    assert!(
        s.blobs().exists(&shared).await.unwrap(),
        "task b still uses the same content, so the file stays"
    );
    assert!(s.screenshot(b, 1).await.unwrap().is_some());

    // Nothing is older than the start of time; everything is older than the far future.
    assert_eq!(s.delete_screenshots(None, Some(0)).await.unwrap(), 0);
    assert_eq!(
        s.delete_screenshots(None, Some(u64::MAX / 2))
            .await
            .unwrap(),
        2
    );
    assert!(s.screenshot(b, 2).await.unwrap().is_none());
    assert!(!s.blobs().exists(&shared).await.unwrap());
    assert_eq!(
        s.steps(b).await.unwrap().len(),
        2,
        "the steps themselves are kept"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Plan, Phase 2: at least 2,000 events per second in batches (WAL on disk).
#[tokio::test]
async fn batched_writes_are_fast() {
    let dir = temp_dir("speed");
    let s = Store::open(&dir).await.unwrap();
    let id = TaskId::new();
    s.create_task(id, &spec("p"), 1).await.unwrap();
    let events: Vec<_> = (1..=10_000u64)
        .map(|seq| {
            env(
                id,
                seq,
                TaskEvent::Thought {
                    step: u32::try_from(seq / 10 + 1).unwrap(),
                    text: "Một ý nghĩ ngắn của model.".into(),
                },
            )
        })
        .collect();
    let started = Instant::now();
    for batch in events.chunks(100) {
        s.append_events(batch).await.unwrap();
    }
    let rate = 10_000.0 / started.elapsed().as_secs_f64();
    let t = Instant::now();
    let back = s.events(id, 9_000, 1_000).await.unwrap();
    let replay_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!("{rate:.0} events/s; replay of 1,000 events: {replay_ms:.1} ms");
    assert_eq!(back.len(), 1_000);
    if !cfg!(debug_assertions) {
        assert!(rate >= 2_000.0, "{rate:.0} events/s");
        assert!(replay_ms < 500.0);
    }
    s.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Any batching of N events reads back as the same N events in order.
    #[test]
    fn events_read_back_in_order(n in 1usize..200, cuts in prop::collection::vec(1usize..50, 0..10)) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (s, _dir) = store().await;
            let id = TaskId::new();
            s.create_task(id, &spec("p"), 1).await.unwrap();
            let events: Vec<_> = (1..=n as u64)
                .map(|seq| env(id, seq, TaskEvent::SystemHint { step: 1, text: format!("note {seq}") }))
                .collect();
            let mut rest = &events[..];
            for c in cuts.iter().chain(std::iter::repeat(&7)) {
                if rest.is_empty() { break; }
                let (batch, tail) = rest.split_at((*c).min(rest.len()));
                s.append_events(batch).await.unwrap();
                rest = tail;
            }
            let back = s.events(id, 0, 10_000).await.unwrap();
            prop_assert_eq!(back, events);
            Ok(())
        })?;
    }
}

#[tokio::test]
async fn research_tasks_keep_their_sub_tasks_findings_and_reports() {
    use rp_protocol::{FindingView, ReportFormat, TaskKind};
    let (store, _dir) = store().await;
    let lead = TaskId::new();
    store
        .create_task_of(lead, None, TaskKind::Research, &spec("q"), 1)
        .await
        .unwrap();
    let a = TaskId::new();
    let b = TaskId::new();
    for c in [a, b] {
        store
            .create_task_of(c, Some(lead), TaskKind::Agent, &spec("sub"), 2)
            .await
            .unwrap();
    }

    // Sub-tasks are not in the task list, but under their parent.
    let list = store.list_tasks(None, None, None, 50).await.unwrap();
    assert_eq!(list.tasks.len(), 1);
    assert_eq!(list.tasks[0].kind, TaskKind::Research);
    assert_eq!(list.tasks[0].parent_id, None);
    let children = store.children(lead).await.unwrap();
    assert_eq!(
        children.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![a, b]
    );
    assert!(children.iter().all(|t| t.parent_id == Some(lead)));

    let finding = |n: u32| FindingView {
        n,
        claim: format!("claim {n}"),
        evidence_quote: "a quote from the page".into(),
        source_url: "https://example.org/a".into(),
        source_title: "A".into(),
        retrieved_at: 1_798_000_000,
        confidence: 0.8,
        subquestion: "s".into(),
        agent: "researcher-1".into(),
    };
    store.add_finding(lead, &finding(2)).await.unwrap();
    store.add_finding(lead, &finding(1)).await.unwrap();
    // The same number again changes nothing.
    let mut again = finding(1);
    again.claim = "other".into();
    store.add_finding(lead, &again).await.unwrap();
    let got = store.findings(lead).await.unwrap();
    assert_eq!(got, vec![finding(1), finding(2)]);
    assert!(store.findings(a).await.unwrap().is_empty());

    assert!(
        store
            .report(lead, ReportFormat::Md)
            .await
            .unwrap()
            .is_none()
    );
    store
        .put_report(lead, ReportFormat::Md, "# old")
        .await
        .unwrap();
    store
        .put_report(lead, ReportFormat::Md, "# Report")
        .await
        .unwrap();
    store
        .put_report(lead, ReportFormat::Csv, "claim,source")
        .await
        .unwrap();
    let md = store.report(lead, ReportFormat::Md).await.unwrap().unwrap();
    assert_eq!(store.read_artifact(&md).await.unwrap(), b"# Report");
    assert!(md.mime.starts_with("text/markdown"));
    assert!(
        store
            .report(lead, ReportFormat::Json)
            .await
            .unwrap()
            .is_none()
    );
}

/// Plan, Phase 6: every migration can be undone and applied again.
#[tokio::test]
async fn migrations_go_down_and_up_again() {
    let (s, _dir) = store().await;
    let latest = s.schema_version().await.unwrap();
    assert!(latest >= 3);
    let id = TaskId::new();
    s.create_task(id, &spec("kept"), 1).await.unwrap();

    s.downgrade(2).await.unwrap();
    assert_eq!(s.schema_version().await.unwrap(), 2);
    s.downgrade(0).await.unwrap();
    assert_eq!(s.schema_version().await.unwrap(), 0);
    assert!(s.task(id).await.is_err(), "the tables are gone");

    s.migrate().await.unwrap();
    assert_eq!(s.schema_version().await.unwrap(), latest);
    s.create_task(id, &spec("again"), 1).await.unwrap();
    assert_eq!(s.task(id).await.unwrap().unwrap().0.prompt, "again");
    if s.backend() == Backend::Postgres {
        // The audit log stays append-only after the round trip.
        s.audit(1, "an", "x", None, "").await.unwrap();
        assert!(s.verify_audit().await.unwrap().is_none());
    }
    s.close().await;
}

#[tokio::test]
async fn migrations_go_down_and_up_again_on_a_file() {
    let dir = temp_dir("down");
    {
        let s = Store::open(&dir).await.unwrap();
        s.create_task(TaskId::new(), &spec("x"), 1).await.unwrap();
        s.downgrade(0).await.unwrap();
        s.close().await;
    }
    let s = Store::open(&dir).await.unwrap();
    assert!(s.schema_version().await.unwrap() >= 3);
    assert!(
        s.list_tasks(None, None, None, 10)
            .await
            .unwrap()
            .tasks
            .is_empty()
    );
    s.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Plan, Phase 6: a backup taken while the store runs restores tasks, events and files.
#[tokio::test]
async fn a_backup_restores_tasks_events_and_files() {
    let dir = temp_dir("backup");
    let s = Store::open(&dir.join("live")).await.unwrap();
    let id = TaskId::new();
    s.create_task(id, &spec("p"), 1).await.unwrap();
    s.append_events(&run_events(id)).await.unwrap();
    let shot = s
        .put_artifact(Some(id), "screenshot", "image/jpeg", b"jpeg bytes")
        .await
        .unwrap();
    s.set_screenshot(id, 1, &shot).await.unwrap();
    s.audit(5, "an", "task.created", Some("t"), "")
        .await
        .unwrap();

    s.backup(&dir.join("copy")).await.unwrap();
    assert!(
        s.backup(&dir.join("copy")).await.is_err(),
        "a backup is not written over another"
    );
    // Written after the backup: not in it.
    s.create_task(TaskId::new(), &spec("later"), 2)
        .await
        .unwrap();
    s.close().await;

    let r = Store::open(&dir.join("copy")).await.unwrap();
    let (t, _, _) = r.task(id).await.unwrap().unwrap();
    assert_eq!(t.state, TaskState::Succeeded);
    assert_eq!(r.events(id, 0, 100).await.unwrap(), run_events(id));
    let a = r.screenshot(id, 1).await.unwrap().unwrap();
    assert_eq!(r.read_artifact(&a).await.unwrap(), b"jpeg bytes");
    assert_eq!(
        r.list_tasks(None, None, None, 10)
            .await
            .unwrap()
            .tasks
            .len(),
        1
    );
    assert_eq!(r.verify_audit().await.unwrap(), None);
    r.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn s3_blobs_round_trip() {
    let Ok(endpoint) = std::env::var("RP_TEST_S3_ENDPOINT") else {
        return;
    };
    let blobs = S3Blobs::new(S3Config {
        endpoint: Some(endpoint),
        region: "us-east-1".into(),
        bucket: "rp-test".into(),
        prefix: format!("t-{}/", uuid::Uuid::now_v7().simple()),
        access_key: std::env::var("RP_TEST_S3_ACCESS_KEY").unwrap(),
        secret_key: std::env::var("RP_TEST_S3_SECRET_KEY").unwrap(),
    })
    .unwrap();
    blobs.ensure_bucket().await.unwrap();
    blobs.ensure_bucket().await.unwrap();
    assert!(!blobs.exists("ab/abc").await.unwrap());
    assert_eq!(blobs.get("ab/abc").await.unwrap(), None);
    blobs.put("ab/abc", b"hello s3").await.unwrap();
    assert!(blobs.exists("ab/abc").await.unwrap());
    assert_eq!(blobs.get("ab/abc").await.unwrap().unwrap(), b"hello s3");
    blobs.delete("ab/abc").await.unwrap();
    assert!(!blobs.exists("ab/abc").await.unwrap());

    // The store with its files in the bucket.
    let dir = temp_dir("s3");
    let s = Store::connect(
        &format!("sqlite:{}", dir.join("db.sqlite").display()),
        Arc::new(blobs),
    )
    .await
    .unwrap();
    let id = TaskId::new();
    s.create_task(id, &spec("p"), 1).await.unwrap();
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let a = s
        .put_artifact(Some(id), "screenshot", "image/jpeg", &big)
        .await
        .unwrap();
    let a = s.artifact(&a).await.unwrap().unwrap();
    assert_eq!(s.read_artifact(&a).await.unwrap(), big);
    assert_eq!(s.delete_screenshots(Some(id), None).await.unwrap(), 1);
    assert!(!s.blobs().exists(&a.key).await.unwrap());
    s.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}
