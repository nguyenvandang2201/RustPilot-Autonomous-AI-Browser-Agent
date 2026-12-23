//! The REST API through the router (no socket): tasks, history, control, approvals and
//! the checks on requests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{TempDir, call, create, start, wait_for, wait_state};
use rp_core::{Limits, TaskId, TaskSpec};
use serde_json::json;
use tower::ServiceExt as _;

#[tokio::test]
async fn a_task_runs_and_its_whole_history_can_be_read() {
    let dir = TempDir::new();
    let t = start(dir.path(), 3, false, 0, 2).await;
    let id = create(&t.app, "Find the price of the shirt.").await;

    let task = wait_state(&t.app, &id, "succeeded").await;
    assert_eq!(task["answer"], "The shirt costs 10 EUR.");
    assert_eq!(task["prompt"], "Find the price of the shirt.");
    assert_eq!(task["spec"]["start_url"], "https://shop.test/");
    assert!(task["finished_ms"].as_u64().unwrap() >= task["created_ms"].as_u64().unwrap());

    let (status, steps) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/steps"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let steps = steps.as_array().unwrap();
    assert!(steps.len() >= 3, "{steps:?}");
    assert_eq!(steps[0]["actions"][0]["name"], "read_page");
    assert_eq!(steps[0]["url"], "https://shop.test/");
    assert_eq!(steps[0]["screenshot"], true);

    // Every event, in order, without gaps.
    let (_, page) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/events?after_seq=0"),
        None,
    )
    .await;
    let events = page["events"].as_array().unwrap();
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e["seq"].as_u64().unwrap(), i as u64 + 1);
    }
    assert_eq!(events.first().unwrap()["type"], "task_started");
    assert_eq!(events.last().unwrap()["type"], "task_finished");
    assert_eq!(task["last_seq"].as_u64().unwrap(), events.len() as u64);
    let (_, later) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/events?after_seq=3&limit=2"),
        None,
    )
    .await;
    assert_eq!(later["events"][0]["seq"], 4);
    assert_eq!(later["next_after_seq"], 5);

    // The screenshot of a step.
    let res = t
        .app
        .clone()
        .oneshot(
            Request::get(format!("/api/v1/tasks/{id}/steps/1/screenshot"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let body = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(&body[..], common::JPEG);

    let (_, list) = call(&t.app, Method::GET, "/api/v1/tasks?status=succeeded", None).await;
    assert_eq!(list["tasks"][0]["id"], id.as_str());
    let (_, list) = call(&t.app, Method::GET, "/api/v1/tasks?q=SHIRT", None).await;
    assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
    let (_, list) = call(
        &t.app,
        Method::GET,
        "/api/v1/tasks?q=nothing-like-this",
        None,
    )
    .await;
    assert!(list["tasks"].as_array().unwrap().is_empty());

    let (status, health) = call(&t.app, Method::GET, "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");
    let res = t
        .app
        .clone()
        .oneshot(Request::get("/api/v1/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let text = String::from_utf8(
        axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        text.contains("rustpilot_tasks{state=\"succeeded\"} 1"),
        "{text}"
    );
    assert!(text.contains("rustpilot_events_written_total"), "{text}");
    // Counted when the task ended: its final state, its steps, its model usage.
    assert!(
        text.contains("rustpilot_tasks_finished_total{state=\"succeeded\"} 1\n"),
        "{text}"
    );
    let steps = task["steps"].as_u64().unwrap();
    assert!(steps > 0);
    assert!(
        text.contains(&format!("rustpilot_task_steps_total {steps}\n")),
        "{text}"
    );
    assert!(
        text.contains("rustpilot_task_duration_seconds_count 1\n"),
        "{text}"
    );
    assert!(
        text.contains("rustpilot_llm_tokens_total{kind=\"cache_read\"}"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "rustpilot_event_delay_seconds_count {}\n",
            events.len()
        )),
        "{text}"
    );
    t.server.shutdown().await;
}

#[tokio::test]
async fn bad_requests_are_refused() {
    let dir = TempDir::new();
    let t = start(dir.path(), 1, false, 0, 1).await;
    let post = |body: serde_json::Value| call(&t.app, Method::POST, "/api/v1/tasks", Some(body));

    assert_eq!(
        post(json!({"prompt": "   "})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(json!({"prompt": "x", "policy_profile": "/etc/passwd"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(json!({"prompt": "x", "model_profile": "nope"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(json!({"prompt": "x", "surprise": true})).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let long = "x".repeat(20_001);
    assert_eq!(
        post(json!({ "prompt": long })).await.0,
        StatusCode::BAD_REQUEST
    );
    let huge = "x".repeat(100_000);
    assert_eq!(
        post(json!({ "prompt": huge })).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let unknown = TaskId::new();
    for path in [
        format!("/api/v1/tasks/{unknown}"),
        format!("/api/v1/tasks/{unknown}/steps"),
        format!("/api/v1/tasks/{unknown}/events"),
        "/api/v1/tasks/not-an-id".to_owned(),
        format!("/api/v1/tasks/{unknown}/steps/1/screenshot"),
        "/api/v1/artifacts/../../etc/passwd".to_owned(),
        "/api/v1/nothing-here".to_owned(),
    ] {
        let (status, body) = call(&t.app, Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(
            body["error"].is_string() || path.contains(".."),
            "{path}: {body}"
        );
    }
    let (status, _) = call(&t.app, Method::GET, "/api/v1/tasks?status=bogus", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A page on another site must not drive the server.
    let res = t
        .app
        .clone()
        .oneshot(
            Request::post("/api/v1/tasks")
                .header(header::HOST, "127.0.0.1:7878")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"prompt":"x"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = t
        .app
        .clone()
        .oneshot(
            Request::post("/api/v1/tasks")
                .header(header::HOST, "127.0.0.1:7878")
                .header(header::ORIGIN, "http://127.0.0.1:7878")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"prompt":"x"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);

    // Without a built UI, other paths explain how to build it.
    let res = t
        .app
        .clone()
        .oneshot(Request::get("/tasks/abc").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let html = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&html).contains("trunk build"));
    t.server.shutdown().await;
}

#[tokio::test]
async fn pause_resume_and_cancel_take_effect_within_a_step() {
    let dir = TempDir::new();
    let t = start(dir.path(), 200, false, 40, 1).await;
    let id = create(&t.app, "A long task.").await;
    wait_for(&t.app, &id, "two steps", |t| {
        t["steps"].as_u64().unwrap_or(0) >= 2
    })
    .await;

    let (status, _) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/pause"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let paused = wait_state(&t.app, &id, "paused").await;
    let at = paused["steps"].as_u64().unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, still) = call(&t.app, Method::GET, &format!("/api/v1/tasks/{id}"), None).await;
    assert_eq!(still["state"], "paused");
    assert_eq!(
        still["steps"].as_u64().unwrap(),
        at,
        "no step runs while paused"
    );

    let (status, _) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/resume"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    wait_for(&t.app, &id, "a step after resuming", |t| {
        t["state"] == "running" && t["steps"].as_u64().unwrap_or(0) > at
    })
    .await;

    let (_, before) = call(&t.app, Method::GET, &format!("/api/v1/tasks/{id}"), None).await;
    let (status, _) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let done = wait_state(&t.app, &id, "cancelled").await;
    assert!(done["steps"].as_u64().unwrap() <= before["steps"].as_u64().unwrap() + 1);
    assert_eq!(done["failure"]["kind"], "cancelled", "{done}");

    let (status, body) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/pause"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (_, page) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/events?limit=1000"),
        None,
    )
    .await;
    let kinds: Vec<_> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_owned())
        .collect();
    assert!(kinds.contains(&"paused".to_owned()) && kinds.contains(&"resumed".to_owned()));
    t.server.shutdown().await;
}

#[tokio::test]
async fn tasks_beyond_the_slots_wait_and_can_be_cancelled_while_queued() {
    let dir = TempDir::new();
    let t = start(dir.path(), 200, false, 20, 1).await;
    let first = create(&t.app, "First.").await;
    wait_state(&t.app, &first, "running").await;
    let second = create(&t.app, "Second.").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (_, task) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{second}"),
        None,
    )
    .await;
    assert_eq!(task["state"], "queued");
    let (_, health) = call(&t.app, Method::GET, "/api/v1/health", None).await;
    assert_eq!(
        (health["running"].as_u64(), health["queued"].as_u64()),
        (Some(1), Some(1))
    );

    call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{second}/cancel"),
        None,
    )
    .await;
    let task = wait_state(&t.app, &second, "cancelled").await;
    assert_eq!(task["steps"], 0);
    call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{first}/cancel"),
        None,
    )
    .await;
    wait_state(&t.app, &first, "cancelled").await;
    t.server.shutdown().await;
}

#[tokio::test]
async fn approvals_are_answered_from_the_api() {
    let dir = TempDir::new();
    let t = start(dir.path(), 1, true, 0, 2).await;
    let id = create(&t.app, "Buy the shirt.").await;
    let task = wait_for(&t.app, &id, "an approval", |t| {
        !t["pending_approvals"].as_array().unwrap().is_empty()
    })
    .await;
    let approval = &task["pending_approvals"][0];
    assert_eq!(approval["risk"], "high");
    let aid = approval["id"].as_str().unwrap();
    let (_, list) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/approvals"),
        None,
    )
    .await;
    assert_eq!(list[0]["id"], aid);

    let (status, _) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/approvals/{aid}"),
        Some(json!({"approve": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &t.app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/approvals/{aid}"),
        Some(json!({"approve": true})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "an approval is answered once"
    );
    wait_state(&t.app, &id, "succeeded").await;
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
    assert_eq!(click["is_error"], false);
    t.server.shutdown().await;
}

#[tokio::test]
async fn history_and_pictures_survive_a_restart() {
    let dir = TempDir::new();
    let t = start(dir.path(), 2, false, 0, 2).await;
    let id = create(&t.app, "Remember me.").await;
    let before = wait_state(&t.app, &id, "succeeded").await;
    let (_, steps_before) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/steps"),
        None,
    )
    .await;

    // A task the server was running when it stopped abruptly.
    let lost = TaskId::new();
    let spec = TaskSpec {
        prompt: "Interrupted.".into(),
        start_url: None,
        limits: Limits {
            max_steps: 5,
            max_duration: Duration::from_secs(60),
            max_cost_usd: 1.0,
        },
        policy_profile: "default".into(),
        model_profile: "default".into(),
    };
    t.server.store().create_task(lost, &spec, 1).await.unwrap();
    t.server.shutdown().await;
    drop(t);

    let t = start(dir.path(), 2, false, 0, 2).await;
    let (status, after) = call(&t.app, Method::GET, &format!("/api/v1/tasks/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after, before);
    let (_, steps_after) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/steps"),
        None,
    )
    .await;
    assert_eq!(steps_after, steps_before);
    let (status, _) = call(
        &t.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/steps/1/screenshot"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, lost) = call(&t.app, Method::GET, &format!("/api/v1/tasks/{lost}"), None).await;
    assert_eq!(lost["state"], "failed");
    assert_eq!(lost["failure"]["kind"], "interrupted", "{lost}");
    t.server.shutdown().await;
}

#[tokio::test]
async fn the_openapi_document_lists_every_route() {
    let dir = TempDir::new();
    let t = start(dir.path(), 0, false, 0, 1).await;
    let (status, doc) = call(&t.app, Method::GET, "/api/openapi.json", None).await;
    assert_eq!(status, StatusCode::OK);
    let paths = doc["paths"].as_object().unwrap();
    for p in [
        "/api/v1/tasks",
        "/api/v1/tasks/{id}",
        "/api/v1/tasks/{id}/steps",
        "/api/v1/tasks/{id}/events",
        "/api/v1/tasks/{id}/pause",
        "/api/v1/tasks/{id}/resume",
        "/api/v1/tasks/{id}/cancel",
        "/api/v1/tasks/{id}/approvals/{approval_id}",
        "/api/v1/tasks/{id}/steps/{step}/screenshot",
        "/api/v1/health",
    ] {
        assert!(paths.contains_key(p), "{p} missing");
    }
    assert!(doc["components"]["schemas"]["TaskSummary"].is_object());
    let res = t
        .app
        .clone()
        .oneshot(Request::get("/api/docs").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    t.server.shutdown().await;
}
