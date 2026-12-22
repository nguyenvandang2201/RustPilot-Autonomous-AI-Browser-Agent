//! REST throughput and latency on a store with history: the plan asks for 200 requests/s
//! with p95 under 30 ms. Requests go through the router without a socket.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TempDir, create, start, wait_state};
use tower::ServiceExt as _;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rest_reads_keep_p95_under_30_ms() {
    let dir = TempDir::new();
    let t = start(dir.path(), 5, false, 0, 8).await;
    let mut ids = Vec::new();
    for i in 0..30 {
        ids.push(create(&t.app, &format!("History task {i}.")).await);
    }
    for id in &ids {
        wait_state(&t.app, id, "succeeded").await;
    }
    let ids = Arc::new(ids);

    let started = Instant::now();
    let mut workers = Vec::new();
    for w in 0..8 {
        let app = t.app.clone();
        let ids = Arc::clone(&ids);
        workers.push(tokio::spawn(async move {
            let mut times = Vec::new();
            for i in 0..250 {
                let id = &ids[(w * 31 + i) % ids.len()];
                let uri = match i % 4 {
                    0 => "/api/v1/tasks?limit=50".to_owned(),
                    1 => format!("/api/v1/tasks/{id}"),
                    2 => format!("/api/v1/tasks/{id}/steps"),
                    _ => format!("/api/v1/tasks/{id}/events?after_seq=0"),
                };
                let t0 = Instant::now();
                let res = app
                    .clone()
                    .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(res.status(), StatusCode::OK);
                axum::body::to_bytes(res.into_body(), 1 << 22)
                    .await
                    .unwrap();
                times.push(t0.elapsed());
            }
            times
        }));
    }
    let mut all: Vec<Duration> = Vec::new();
    for w in workers {
        all.extend(w.await.unwrap());
    }
    let total = started.elapsed();
    all.sort_unstable();
    let p95 = all[all.len() * 95 / 100];
    let rps = all.len() as f64 / total.as_secs_f64();
    println!(
        "{} requests in {total:?}: {rps:.0}/s, p50 {:?}, p95 {p95:?}",
        all.len(),
        all[all.len() / 2]
    );
    assert!(rps > 200.0, "{rps:.0} requests/s");
    assert!(p95 < Duration::from_millis(30), "p95 {p95:?}");
    t.server.shutdown().await;
}
