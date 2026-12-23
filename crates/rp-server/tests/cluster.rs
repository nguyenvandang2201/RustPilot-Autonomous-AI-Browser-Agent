//! Cluster mode: the server queues tasks on NATS and a worker runs them. Skipped unless
//! `RP_TEST_NATS_URL` is set (e.g. `nats://127.0.0.1:4222`, `nats-server -js`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{
    AuthConfig, FakeBrowsers, Scripts, TempDir, call, create, start_with, wait_for, wait_state,
};
use rp_orchestrator::dist::{Cluster, ClusterConfig, Worker, WorkerConfig};
use serde_json::json;

/// A namespace of its own on the test NATS, if there is one.
fn config() -> Option<ClusterConfig> {
    let Ok(url) = std::env::var("RP_TEST_NATS_URL") else {
        eprintln!("RP_TEST_NATS_URL is not set: skipped");
        return None;
    };
    let id = rp_core::TaskId::new().to_string().replace('-', "");
    Some(ClusterConfig {
        url,
        name: "rp-server-test".into(),
        replicas: 1,
        namespace: format!("s{}", &id[..20]),
        ..ClusterConfig::default()
    })
}

async fn cluster() -> Option<Cluster> {
    Some(Cluster::connect(&config()?).await.unwrap())
}

/// A worker running tasks of `Scripts { steps, click }` until the returned sender is used.
fn worker(
    c: &Cluster,
    runs: &std::path::Path,
    steps: usize,
    click: bool,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let w = Worker::new(
        c.clone(),
        Arc::new(Scripts { steps, click }),
        Arc::new(FakeBrowsers {
            delay: Duration::from_millis(20),
        }),
        WorkerConfig {
            id: "w1".into(),
            slots: 2,
            runs_dir: runs.to_path_buf(),
            approval_timeout: Duration::from_secs(30),
            max_attempts: 3,
            checkpoint_key: None,
            secrets: None,
            version: "test".into(),
        },
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(async move {
        w.run(
            async {
                let _ = stopped.await;
            },
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    });
    (stop, run)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_runs_the_task_and_the_server_shows_everything() {
    let Some(c) = cluster().await else { return };
    let dir = TempDir::new();
    let runs = TempDir::new();
    let (stop, run) = worker(&c, runs.path(), 2, true);
    let t = start_with(dir.path(), 2, true, 0, 1, |config| {
        config.auth = AuthConfig::disabled();
        config.cluster = Some(c.clone());
    })
    .await;

    let id = create(&t.app, "Buy the shirt.").await;
    let task = wait_for(&t.app, &id, "an approval", |t| {
        !t["pending_approvals"].as_array().unwrap().is_empty()
    })
    .await;
    assert_eq!(task["state"], "awaiting_approval");
    let approval = &task["pending_approvals"][0];
    assert_eq!(approval["screenshot"], true, "the picture came with it");
    let aid = approval["id"].as_str().unwrap();
    let (status, _) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/approvals/{aid}"),
        Some(json!({"approve": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_state(&t.app, &id, "succeeded").await;

    let (_, events) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/events"),
        None,
    )
    .await;
    let seqs: Vec<u64> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    let want: Vec<u64> = (1..=seqs.len() as u64).collect();
    assert_eq!(seqs, want);
    let (_, steps) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/steps"),
        None,
    )
    .await;
    let click = steps
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["actions"].as_array().unwrap().clone())
        .find(|a| a["name"] == "left_click")
        .unwrap();
    assert_eq!(click["is_error"], false, "the approved click ran");
    let (status, _) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/steps/1/screenshot"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the worker's screenshot is stored");

    let (status, _) = call(
        &t.app,
        Method::POST,
        "/api/v1/tasks",
        Some(json!({ "prompt": "Compare prices.", "mode": "research" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "research needs a single server"
    );

    stop.send(()).unwrap();
    run.await.unwrap();
    t.server.shutdown().await;
    c.remove_everything().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_cancelled_before_a_worker_takes_it_never_runs() {
    let Some(c) = cluster().await else { return };
    let dir = TempDir::new();
    let runs = TempDir::new();
    let t = start_with(dir.path(), 1, false, 0, 1, |config| {
        config.auth = AuthConfig::disabled();
        config.cluster = Some(c.clone());
    })
    .await;
    let id = create(&t.app, "Read the page.").await;
    let (status, _) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    wait_state(&t.app, &id, "cancelled").await;

    let (stop, run) = worker(&c, runs.path(), 1, false);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while c.queue_depth().await.unwrap() != (0, 0) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the worker drops the job"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (_, events) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/events"),
        None,
    )
    .await;
    assert!(events["events"].as_array().unwrap().is_empty(), "{events}");
    stop.send(()).unwrap();
    run.await.unwrap();
    t.server.shutdown().await;
    c.remove_everything().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tasks_go_on_after_the_server_restarts() {
    let Some(c) = cluster().await else { return };
    let dir = TempDir::new();
    let runs = TempDir::new();
    let adjust = |config: &mut rp_server::ServerConfig| {
        config.auth = AuthConfig::disabled();
        config.cluster = Some(c.clone());
    };
    // Queued while no worker runs, and the server stops.
    let t = start_with(dir.path(), 1, false, 0, 1, adjust).await;
    let id = create(&t.app, "Read the page.").await;
    t.server.shutdown().await;
    drop(t);

    let t = start_with(dir.path(), 1, false, 0, 1, adjust).await;
    let (stop, run) = worker(&c, runs.path(), 1, false);
    wait_state(&t.app, &id, "succeeded").await;
    let (_, metrics) = {
        let res = tower::ServiceExt::oneshot(
            t.app.clone(),
            axum::http::Request::get("/api/v1/metrics")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        let body = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        ((), String::from_utf8(body.to_vec()).unwrap())
    };
    assert!(metrics.contains("rustpilot_workers 1"), "{metrics}");
    assert!(metrics.contains("rustpilot_worker_slots 2"), "{metrics}");
    stop.send(()).unwrap();
    run.await.unwrap();
    t.server.shutdown().await;
    c.remove_everything().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_whose_cluster_state_was_lost_ends_instead_of_starting_over() {
    let Some(config) = config() else { return };
    let c = Cluster::connect(&config).await.unwrap();
    let dir = TempDir::new();
    let runs = TempDir::new();
    let (_stop, run) = worker(&c, runs.path(), 2, true);
    let adjust = |c: Cluster| {
        move |config: &mut rp_server::ServerConfig| {
            config.auth = AuthConfig::disabled();
            config.cluster = Some(c.clone());
        }
    };
    let t = start_with(dir.path(), 2, true, 0, 1, adjust(c.clone())).await;
    let id = create(&t.app, "Buy the shirt.").await;
    // Started, and waiting for an approval when everything stops.
    wait_state(&t.app, &id, "awaiting_approval").await;
    run.abort();
    let _ = run.await;
    t.server.shutdown().await;
    drop(t);

    // NATS loses its data: the same namespace, empty.
    c.remove_everything().await.unwrap();
    let c = Cluster::connect(&config).await.unwrap();
    let t = start_with(dir.path(), 2, true, 0, 1, adjust(c.clone())).await;
    let task = wait_state(&t.app, &id, "failed").await;
    let detail = task["failure"]["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("no longer has this task's state"), "{task}");
    assert!(
        c.has_ended(id.parse().unwrap()).await.unwrap(),
        "a worker would skip the job"
    );
    t.server.shutdown().await;
    c.remove_everything().await.unwrap();
}
