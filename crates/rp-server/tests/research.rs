//! Research tasks through the API: the lead and its researchers are stored as a tree,
//! findings and the report can be read, and cancelling the lead stops the researchers.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{AuthConfig, FakeBrowsers, TempDir, call, wait_for, wait_state};
use rp_llm::{ModelSettings, SessionSetup, StructuredRequest};
use rp_server::{LlmChoice, LlmSource, Server, ServerConfig};
use rp_testkit::RoutedProvider;
use rp_testkit::scripted::{Step, answer, calls, fixed};
use serde_json::{Value, json};
use tower::ServiceExt as _;

fn researcher(url: &str, claim: &str, quote: &str) -> Vec<Step> {
    vec![
        fixed(calls(vec![("navigate", json!({"url": url}))])),
        fixed(calls(vec![("get_page_text", json!({}))])),
        fixed(calls(vec![(
            "record_finding",
            json!({"claim": claim, "evidence_quote": quote, "confidence": 0.9}),
        )])),
        fixed(answer("Done.")),
    ]
}

fn route(setup: &SessionSetup) -> Vec<Step> {
    let t = &setup.task;
    if t.contains("sub-question: Dân số") {
        researcher(
            "https://stats.test/lanh",
            "Lanh Hải có 2,4 triệu dân (2025)",
            "dân số của thành phố là 2,4 triệu người",
        )
    } else if t.contains("sub-question: Cảng") {
        researcher(
            "https://port.test/lanh",
            "Cảng Lanh Hải đón 14 triệu tấn hàng mỗi năm",
            "đón 14 triệu tấn hàng mỗi năm",
        )
    } else {
        vec![fixed(answer("Nothing to do."))]
    }
}

fn answers(r: &StructuredRequest) -> Option<Value> {
    let props = &r.schema["properties"];
    if props.get("subquestions").is_some() {
        Some(json!({"subquestions": [
            {"question": "Dân số", "keywords": ["dân số Lanh Hải"], "source_kind": "official statistics"},
            {"question": "Cảng", "keywords": ["cảng Lanh Hải"], "source_kind": "any"}
        ]}))
    } else if props.get("sections").is_some() {
        Some(json!({"sections": [{"heading": "Trả lời", "sentences": [
            {"text": "Lanh Hải có 2,4 triệu dân và cảng đón 14 triệu tấn hàng mỗi năm.", "claims": [1, 2]}
        ]}]}))
    } else {
        None
    }
}

/// Every task gets a routed model; `delay` slows each of its turns.
struct Routed {
    delay: Duration,
}

impl LlmSource for Routed {
    fn choose(&self, _profile: &str) -> Result<LlmChoice, String> {
        let provider = RoutedProvider::new(route)
            .with_answers(answers)
            .with_delay(self.delay);
        Ok(LlmChoice {
            provider: Arc::new(provider),
            actor: ModelSettings {
                model: "scripted".into(),
                effort: Some("low".into()),
                max_tokens: 1000,
                ..Default::default()
            },
            judge: None,
            features: Default::default(),
            options: Default::default(),
        })
    }
}

async fn server(dir: &std::path::Path, delay: Duration) -> axum::Router {
    let mut config = ServerConfig::new(dir.to_path_buf());
    config.auth = AuthConfig::disabled();
    config.policy_profiles.push("test".into());
    config.research.search_url = None;
    config.research.obey_robots = false;
    let server = Server::start(
        config,
        Arc::new(Routed { delay }),
        Arc::new(FakeBrowsers {
            delay: Duration::from_millis(1),
        }),
    )
    .await
    .unwrap();
    server.router()
}

async fn research(app: &axum::Router, researchers: u32) -> String {
    let (status, task) = call(
        app,
        Method::POST,
        "/api/v1/tasks",
        Some(json!({
            "prompt": "Lanh Hải có bao nhiêu dân và cảng lớn đến đâu?",
            "mode": "research",
            "researchers": researchers,
            "max_cost_usd": 5.0,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    assert_eq!(task["kind"], "research");
    task["id"].as_str().unwrap().to_owned()
}

/// A GET that keeps the body as bytes, with the response headers.
async fn raw(app: &axum::Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn a_research_task_runs_researchers_as_sub_tasks_and_writes_a_cited_report() {
    let dir = TempDir::new();
    let app = server(dir.path(), Duration::ZERO).await;
    let id = research(&app, 2).await;
    let task = wait_for(&app, &id, "the end", |t| {
        t["state"] == "succeeded" || t["state"] == "failed"
    })
    .await;
    assert_eq!(task["state"], "succeeded", "{task}");
    let answer = task["answer"].as_str().unwrap();
    assert!(answer.contains("2,4 triệu dân"), "{answer}");
    assert!(answer.contains("https://stats.test/lanh"), "{answer}");

    // The researchers are sub-tasks: listed under the lead, not in the task list.
    let (_, list) = call(&app, Method::GET, "/api/v1/tasks", None).await;
    let ids: Vec<&str> = list["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![id.as_str()]);
    let (status, children) = call(
        &app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/children"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let children = children["tasks"].as_array().unwrap();
    assert_eq!(children.len(), 2, "{children:?}");
    for c in children {
        assert_eq!(c["parent_id"], id.as_str());
        assert_eq!(c["kind"], "agent");
        assert_eq!(c["state"], "succeeded", "{c}");
        // Their steps are stored like any task's.
        let cid = c["id"].as_str().unwrap();
        let (_, steps) = call(
            &app,
            Method::GET,
            &format!("/api/v1/tasks/{cid}/steps"),
            None,
        )
        .await;
        assert!(steps.as_array().unwrap().len() >= 3, "{steps}");
    }

    let (_, findings) = call(
        &app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/findings"),
        None,
    )
    .await;
    let findings = findings["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 2, "{findings:?}");
    let mut numbers: Vec<u64> = findings.iter().map(|f| f["n"].as_u64().unwrap()).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, vec![1, 2]);
    assert!(
        findings
            .iter()
            .all(|f| f["agent"].as_str().unwrap().starts_with("researcher-"))
    );

    let (status, headers, md) = raw(&app, &format!("/api/v1/tasks/{id}/report/md")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(md.contains("[1]") && md.contains("[2]"), "{md}");
    assert!(
        headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/markdown")
    );
    let (status, _, json) = raw(&app, &format!("/api/v1/tasks/{id}/report/json")).await;
    assert_eq!(status, StatusCode::OK);
    let report: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["claims"].as_array().unwrap().len(), 2);
    let (status, _, csv) = raw(&app, &format!("/api/v1/tasks/{id}/report/csv")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.contains("port.test"), "{csv}");
    let (status, _, _) = raw(&app, &format!("/api/v1/tasks/{id}/report/xml")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn research_requests_are_checked() {
    let dir = TempDir::new();
    let app = server(dir.path(), Duration::ZERO).await;
    for body in [
        json!({"prompt": "q", "mode": "research", "researchers": 9}),
        json!({"prompt": "q", "mode": "research", "researchers": 0}),
        json!({"prompt": "q", "researchers": 2}),
        json!({"prompt": "q", "mode": "survey"}),
    ] {
        let (status, _) = call(&app, Method::POST, "/api/v1/tasks", Some(body.clone())).await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
            "{body}: {status}"
        );
    }
    // An agent task has no findings or report.
    let agent = common::create(&app, "buy a shirt").await;
    let (_, findings) = call(
        &app,
        Method::GET,
        &format!("/api/v1/tasks/{agent}/findings"),
        None,
    )
    .await;
    assert_eq!(findings["findings"], json!([]));
    let (status, _, _) = raw(&app, &format!("/api/v1/tasks/{agent}/report/md")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn cancelling_a_research_task_stops_its_researchers() {
    let dir = TempDir::new();
    // Every model turn takes a second: the researchers are mid-run when the lead is cancelled.
    let app = server(dir.path(), Duration::from_secs(1)).await;
    let id = research(&app, 2).await;
    let start = Instant::now();
    loop {
        let (_, c) = call(
            &app,
            Method::GET,
            &format!("/api/v1/tasks/{id}/children"),
            None,
        )
        .await;
        if c["tasks"]
            .as_array()
            .is_some_and(|t| t.len() == 2 && t.iter().all(|x| x["state"] == "running"))
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "no researchers: {c}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let cancelled_at = Instant::now();
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/v1/tasks/{id}/cancel"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    wait_state(&app, &id, "cancelled").await;
    let (_, c) = call(
        &app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/children"),
        None,
    )
    .await;
    for t in c["tasks"].as_array().unwrap() {
        assert_eq!(t["state"], "cancelled", "{t}");
    }
    let took = cancelled_at.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
}
