//! Load and chaos in cluster mode: one server, four workers, 200 tasks at once with a model
//! that takes 2–5 s a turn. During the run one worker dies (its tasks stop without a word)
//! and one is drained (as in a rolling upgrade); every task must still end, once, with its
//! events in order.
//!
//! Needs NATS (`RP_TEST_NATS_URL`) and about two minutes:
//! `RP_TEST_NATS_URL=nats://127.0.0.1:4222 cargo nextest run -p rp-server --test cluster_load --run-ignored only`

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::http::Method;
use common::{AuthConfig, FakeBrowsers, TempDir, call, start_with};
use rp_llm::ModelSettings;
use rp_orchestrator::dist::{Cluster, ClusterConfig, Worker, WorkerConfig};
use rp_server::{LlmChoice, LlmSource};
use rp_testkit::scripted::{RoutedProvider, Step, answer, calls, step};
use serde_json::{Value, json};

const TASKS: usize = 200;
const WORKERS: usize = 4;
const SLOTS: usize = 50;

/// Three turns: read the page twice, answer.
fn script() -> Vec<Step> {
    vec![
        step(|_| calls(vec![("read_page", json!({}))])),
        step(|_| calls(vec![("read_page", json!({}))])),
        step(|_| answer("Done.")),
    ]
}

/// A model taking 2–5 s a turn (a different delay for each task).
struct SlowModel {
    n: AtomicU64,
    resumed: Arc<std::sync::Mutex<Vec<String>>>,
}

impl LlmSource for SlowModel {
    fn choose(&self, _profile: &str) -> Result<LlmChoice, String> {
        let n = self.n.fetch_add(1, Ordering::Relaxed);
        let delay = Duration::from_millis(2000 + (n * 937) % 3000);
        let mut provider = RoutedProvider::new(|_| script()).with_delay(delay);
        provider.resumed = Arc::clone(&self.resumed);
        Ok(LlmChoice {
            provider: Arc::new(provider),
            actor: ModelSettings {
                model: "scripted".into(),
                effort: None,
                max_tokens: 1000,
                ..Default::default()
            },
            judge: None,
            features: Default::default(),
            options: Default::default(),
        })
    }
}

async fn connect(url: &str, ns: &str, name: &str) -> Cluster {
    Cluster::connect(&ClusterConfig {
        url: url.to_owned(),
        name: name.to_owned(),
        replicas: 1,
        namespace: ns.to_owned(),
        ..ClusterConfig::default()
    })
    .await
    .unwrap()
}

struct Running {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    run: tokio::task::JoinHandle<()>,
}

async fn start_worker(
    url: &str,
    ns: &str,
    id: &str,
    runs: &std::path::Path,
    model: &Arc<SlowModel>,
    grace: Duration,
) -> Running {
    let w = Worker::new(
        connect(url, ns, id).await,
        Arc::clone(model) as Arc<dyn LlmSource>,
        Arc::new(FakeBrowsers {
            delay: Duration::from_millis(50),
        }),
        WorkerConfig {
            id: id.into(),
            slots: SLOTS,
            runs_dir: runs.join(id),
            approval_timeout: Duration::from_secs(30),
            max_attempts: 5,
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
            grace,
        )
        .await
        .unwrap();
    });
    Running {
        stop: Some(stop),
        run,
    }
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "load test: needs NATS (RP_TEST_NATS_URL) and about two minutes"]
async fn two_hundred_tasks_survive_a_dead_worker_and_a_drain() {
    // `--run-ignored only` runs it with the Chrome tests too, where there is no NATS.
    let Ok(url) = std::env::var("RP_TEST_NATS_URL") else {
        eprintln!("RP_TEST_NATS_URL is not set: skipped");
        return;
    };
    let id = rp_core::TaskId::new().to_string().replace('-', "");
    let ns = format!("load{}", &id[..16]);
    let coordinator = connect(&url, &ns, "load-server").await;
    let dir = TempDir::new();
    let runs = TempDir::new();
    let resumed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let model = Arc::new(SlowModel {
        n: AtomicU64::new(0),
        resumed: Arc::clone(&resumed),
    });

    let mut workers = Vec::new();
    for i in 0..WORKERS {
        // w3 is the one drained: it hands its tasks over after 2 s.
        let grace = if i == 2 {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(30)
        };
        workers.push(
            start_worker(
                &url,
                &ns,
                &format!("w{}", i + 1),
                runs.path(),
                &model,
                grace,
            )
            .await,
        );
    }
    let cluster = coordinator.clone();
    let t = start_with(dir.path(), 1, false, 0, 1, move |config| {
        config.auth = AuthConfig::disabled();
        config.cluster = Some(cluster);
    })
    .await;

    let started = Instant::now();
    let mut ids = Vec::with_capacity(TASKS);
    for i in 0..TASKS {
        let (status, task) = call(
            &t.app,
            Method::POST,
            "/api/v1/tasks",
            Some(json!({ "prompt": format!("Task {i}: read the page."), "start_url": "https://shop.test/" })),
        )
        .await;
        assert_eq!(status.as_u16(), 201, "{task}");
        ids.push(task["id"].as_str().unwrap().to_owned());
    }
    let submitted = started.elapsed();

    // Worker 2 dies 4 s in: no drain, no goodbye.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let dead = workers.remove(1);
    dead.run.abort();
    let killed_ms = now_ms();
    // Worker 3 is drained 2 s later, and a new worker takes its place.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut drained = workers.remove(1);
    drained.stop.take().unwrap().send(()).unwrap();
    let drained_ms = now_ms();
    workers.push(
        start_worker(
            &url,
            &ns,
            "w5",
            runs.path(),
            &model,
            Duration::from_secs(30),
        )
        .await,
    );

    // Every task ends.
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut summaries: BTreeMap<String, Value> = BTreeMap::new();
    while summaries.len() < TASKS {
        assert!(
            Instant::now() < deadline,
            "{} of {TASKS} tasks ended",
            summaries.len()
        );
        for id in &ids {
            if summaries.contains_key(id) {
                continue;
            }
            let (_, task) = call(&t.app, Method::GET, &format!("/api/v1/tasks/{id}"), None).await;
            let state = task["state"].as_str().unwrap_or("");
            if matches!(state, "succeeded" | "failed" | "cancelled") {
                summaries.insert(id.clone(), task);
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let wall = started.elapsed();
    drained.run.await.unwrap();

    // Each ended once, with its events in order, and the moved ones went on quickly.
    let mut durations = Vec::new();
    let mut recoveries = Vec::new();
    let mut moved = 0;
    for id in &ids {
        let task = &summaries[id];
        assert_eq!(task["state"], "succeeded", "{task}");
        let (_, page) = call(
            &t.app,
            Method::GET,
            &format!("/api/v1/tasks/{id}/events?limit=1000"),
            None,
        )
        .await;
        let events = page["events"].as_array().unwrap();
        let seqs: Vec<u64> = events.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
        let want: Vec<u64> = (1..=seqs.len() as u64).collect();
        assert_eq!(seqs, want, "the events of {id} are numbered without gaps");
        let count = |kind: &str| events.iter().filter(|e| e["type"] == kind).count();
        assert_eq!(count("task_started"), 1, "{id} started once");
        assert_eq!(count("task_finished"), 1, "{id} ended once");
        let ts: Vec<u64> = events
            .iter()
            .map(|e| e["ts_ms"].as_u64().unwrap())
            .collect();
        durations.push(ts[ts.len() - 1] - ts[0]);
        // A task its worker left goes quiet until another takes it.
        let gap = ts
            .windows(2)
            .filter(|w| w[0] <= drained_ms.max(killed_ms) && w[1] >= killed_ms.min(drained_ms))
            .map(|w| w[1] - w[0])
            .max()
            .unwrap_or(0);
        if gap > 6000 {
            moved += 1;
            recoveries.push(gap);
        }
    }
    durations.sort_unstable();
    recoveries.sort_unstable();
    let resumed = resumed.lock().unwrap().len();
    let (delay_p50, delay_p95, delayed) = event_delay(&metrics_text(&t.app).await);
    eprintln!(
        "{TASKS} tasks on {WORKERS} workers: submitted in {:.1}s, all ended after {:.1}s; \
         task time p50 {:.1}s p95 {:.1}s; {resumed} conversations resumed, {moved} tasks went \
         quiet while moving, longest pause p50 {:.1}s max {:.1}s; {delayed} events reached the \
         server, delay p50 <= {delay_p50}s p95 <= {delay_p95}s",
        submitted.as_secs_f64(),
        wall.as_secs_f64(),
        percentile(&durations, 0.5) as f64 / 1000.0,
        percentile(&durations, 0.95) as f64 / 1000.0,
        recoveries
            .first()
            .map_or(0.0, |_| percentile(&recoveries, 0.5) as f64 / 1000.0),
        recoveries.last().map_or(0.0, |r| *r as f64 / 1000.0),
    );
    assert!(
        resumed > 0,
        "the dead and the drained workers' tasks went on elsewhere"
    );
    assert!(
        delay_p95 <= 0.3,
        "events took more than 300 ms (p95) to reach the server"
    );
    assert!(
        recoveries.last().copied().unwrap_or(0) <= 60_000,
        "a task waited more than a minute for a new worker"
    );

    for mut w in workers {
        if let Some(s) = w.stop.take() {
            let _ = s.send(());
        }
        w.run.await.unwrap();
    }
    t.server.shutdown().await;
    coordinator.remove_everything().await.unwrap();
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn metrics_text(app: &axum::Router) -> String {
    let res = tower::ServiceExt::oneshot(
        app.clone(),
        axum::http::Request::get("/api/v1/metrics")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    let body = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

/// The bucket bounds the median and the 95th percentile of the event delay fall in, and the
/// number of events.
fn event_delay(metrics: &str) -> (f64, f64, u64) {
    let buckets: Vec<(f64, u64)> = metrics
        .lines()
        .filter_map(|l| l.strip_prefix("rustpilot_event_delay_seconds_bucket{le=\""))
        .filter_map(|l| {
            let (le, n) = l.split_once("\"} ")?;
            Some((le.parse().unwrap_or(f64::INFINITY), n.parse().ok()?))
        })
        .collect();
    let total = buckets.last().map_or(0, |b| b.1);
    let at = |q: f64| {
        buckets
            .iter()
            .find(|b| b.1 as f64 >= q * total as f64)
            .map_or(f64::INFINITY, |b| b.0)
    };
    (at(0.5), at(0.95), total)
}
