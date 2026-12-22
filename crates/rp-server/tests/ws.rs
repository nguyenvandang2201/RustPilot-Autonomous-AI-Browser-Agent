//! The WebSocket on a real socket: replay then live, reconnecting, the live view of
//! parallel tasks, control and approvals, and latency with many subscribers.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use axum::http::Method;
use common::{TempDir, call, create, listen, start, wait_for, wait_state};
use futures::{SinkExt as _, StreamExt as _};
use rp_core::{EventEnvelope, TaskEvent, TaskId};
use rp_protocol::{ClientMsg, ControlAction, ServerMsg, decode_frame};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug)]
enum Got {
    Msg(Box<ServerMsg>),
    Frame(TaskId),
}

async fn connect(url: &str) -> Ws {
    tokio_tungstenite::connect_async(url).await.unwrap().0
}

async fn send(ws: &mut Ws, msg: &ClientMsg) {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into()))
        .await
        .unwrap();
}

async fn next(ws: &mut Ws) -> Got {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(15), ws.next())
            .await
            .expect("no message within 15 s")
            .expect("the socket closed")
            .unwrap();
        match m {
            Message::Text(t) => {
                return Got::Msg(Box::new(serde_json::from_str(t.as_str()).unwrap()));
            }
            Message::Binary(b) => return Got::Frame(decode_frame(&b).unwrap().0),
            _ => {}
        }
    }
}

fn subscribe(id: TaskId, after_seq: u64) -> ClientMsg {
    ClientMsg::Subscribe {
        task_id: id,
        after_seq,
    }
}

fn is_finished(e: &EventEnvelope) -> bool {
    matches!(e.event, TaskEvent::TaskFinished { .. })
}

/// Reads one task's events until it finishes; also counts frames and marks.
struct Seen {
    events: Vec<EventEnvelope>,
    replayed: Option<u64>,
    frames: usize,
    marks: usize,
}

async fn read_to_end(ws: &mut Ws, id: TaskId) -> Seen {
    let mut seen = Seen {
        events: Vec::new(),
        replayed: None,
        frames: 0,
        marks: 0,
    };
    loop {
        match next(ws).await {
            Got::Frame(t) => {
                assert_eq!(t, id);
                seen.frames += 1;
            }
            Got::Msg(m) => match *m {
                ServerMsg::Event { event } => {
                    let done = is_finished(&event);
                    seen.events.push(event);
                    if done {
                        return seen;
                    }
                }
                ServerMsg::Replayed { last_seq, .. } => seen.replayed = Some(last_seq),
                ServerMsg::Highlight {
                    highlight: Some(_), ..
                } => seen.marks += 1,
                _ => {}
            },
        }
    }
}

fn assert_contiguous(events: &[EventEnvelope], from: u64) {
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e.seq, from + i as u64, "a gap or a repeat at {i}");
    }
}

#[tokio::test]
async fn a_subscriber_gets_the_replay_then_live_events_pictures_and_marks() {
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 8, false, 30, 2).await).await;
    let id: TaskId = create(&s.app, "Watch me.").await.parse().unwrap();
    wait_for(&s.app, &id.to_string(), "two steps", |t| {
        t["steps"].as_u64().unwrap_or(0) >= 2
    })
    .await;

    let mut ws = connect(&s.ws_url()).await;
    send(&mut ws, &subscribe(id, 0)).await;
    let seen = read_to_end(&mut ws, id).await;
    assert_contiguous(&seen.events, 1);
    let replayed = seen.replayed.expect("a replayed message");
    assert!(
        replayed >= 3,
        "the steps so far came as a replay ({replayed})"
    );
    assert!(seen.frames >= 1, "live pictures");
    assert!(seen.marks >= 1, "marks of the element acted on");

    // The same as the stored log.
    let (_, page) = call(
        &s.app,
        Method::GET,
        &format!("/api/v1/tasks/{id}/events?limit=1000"),
        None,
    )
    .await;
    let stored: Vec<EventEnvelope> = serde_json::from_value(page["events"].clone()).unwrap();
    assert_eq!(stored, seen.events);
    s.stop().await;
}

#[tokio::test]
async fn a_client_that_reconnects_from_its_last_seq_misses_nothing() {
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 12, false, 20, 2).await).await;
    let id: TaskId = create(&s.app, "Reconnect.").await.parse().unwrap();

    let mut ws = connect(&s.ws_url()).await;
    send(&mut ws, &subscribe(id, 0)).await;
    let mut events = Vec::new();
    while events.len() < 6 {
        if let Got::Msg(m) = next(&mut ws).await
            && let ServerMsg::Event { event } = *m
        {
            events.push(event);
        }
    }
    drop(ws);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut ws = connect(&s.ws_url()).await;
    send(&mut ws, &subscribe(id, events.last().unwrap().seq)).await;
    let rest = read_to_end(&mut ws, id).await;
    events.extend(rest.events);
    assert_contiguous(&events, 1);
    s.stop().await;
}

#[tokio::test]
async fn a_finished_task_replays_a_thousand_events_quickly() {
    let dir = TempDir::new();
    let t = start(dir.path(), 0, false, 0, 1).await;
    let id = TaskId::new();
    let spec: rp_core::TaskSpec = serde_json::from_value(serde_json::json!({
        "prompt": "Old task.", "start_url": null,
        "limits": {"max_steps": 5, "max_duration": 60, "max_cost_usd": 1.0},
        "policy_profile": "default", "model_profile": "default"
    }))
    .unwrap();
    t.server.store().create_task(id, &spec, 1).await.unwrap();
    let batch: Vec<EventEnvelope> = (1..=1000)
        .map(|seq| EventEnvelope {
            task_id: id,
            seq,
            ts_ms: seq,
            event: TaskEvent::Thought {
                step: u32::try_from(seq / 10 + 1).unwrap(),
                text: format!("thought {seq}"),
            },
        })
        .collect();
    t.server.store().append_events(&batch).await.unwrap();
    let s = listen(t).await;

    let mut ws = connect(&s.ws_url()).await;
    let started = Instant::now();
    send(&mut ws, &subscribe(id, 0)).await;
    let mut got = Vec::new();
    loop {
        if let Got::Msg(m) = next(&mut ws).await {
            match *m {
                ServerMsg::Event { event } => got.push(event),
                ServerMsg::Replayed { last_seq, .. } => {
                    assert_eq!(last_seq, 1000);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
    }
    let took = started.elapsed();
    assert_eq!(got, batch);
    println!("replay of 1000 events: {took:?}");
    assert!(took < Duration::from_millis(500), "replay took {took:?}");

    // An unknown task is an error, not a hang.
    send(&mut ws, &subscribe(TaskId::new(), 0)).await;
    assert!(matches!(next(&mut ws).await, Got::Msg(m) if matches!(*m, ServerMsg::Error { .. })));
    s.stop().await;
}

#[tokio::test]
async fn five_parallel_tasks_each_have_their_own_live_view() {
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 200, false, 20, 5).await).await;
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(
            create(&s.app, &format!("Task {i}."))
                .await
                .parse::<TaskId>()
                .unwrap(),
        );
    }
    for id in &ids {
        wait_state(&s.app, &id.to_string(), "running").await;
    }
    let (_, health) = call(&s.app, Method::GET, "/api/v1/health", None).await;
    assert_eq!(health["running"], 5);

    let mut all = connect(&s.ws_url()).await;
    for id in &ids {
        send(&mut all, &subscribe(*id, 0)).await;
    }
    let mut one = connect(&s.ws_url()).await;
    send(&mut one, &subscribe(ids[2], 0)).await;

    let mut seen = HashSet::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.len() < 5 && Instant::now() < deadline {
        if let Got::Frame(id) = next(&mut all).await {
            assert!(ids.contains(&id));
            seen.insert(id);
        }
    }
    assert_eq!(seen.len(), 5, "every task sent pictures");
    let mut frames = 0;
    while frames < 5 {
        if let Got::Frame(id) = next(&mut one).await {
            assert_eq!(id, ids[2], "a subscriber sees only its task");
            frames += 1;
        }
    }
    for id in &ids {
        call(
            &s.app,
            Method::POST,
            &format!("/api/v1/tasks/{id}/cancel"),
            None,
        )
        .await;
    }
    for id in &ids {
        wait_state(&s.app, &id.to_string(), "cancelled").await;
    }
    s.stop().await;
}

#[tokio::test]
async fn control_and_approvals_work_over_the_socket() {
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 1, true, 10, 2).await).await;
    let id: TaskId = create(&s.app, "Buy it.").await.parse().unwrap();
    let mut ws = connect(&s.ws_url()).await;
    send(&mut ws, &subscribe(id, 0)).await;
    let approval = loop {
        if let Got::Msg(m) = next(&mut ws).await
            && let ServerMsg::Approval { approval, .. } = *m
        {
            break approval;
        }
    };
    send(
        &mut ws,
        &ClientMsg::Approve {
            task_id: id,
            approval_id: approval.id.clone(),
            approve: false,
            value: None,
            note: Some("not this one".into()),
        },
    )
    .await;
    let mut closed = false;
    let mut refused = false;
    loop {
        if let Got::Msg(m) = next(&mut ws).await {
            match *m {
                ServerMsg::ApprovalClosed { approval_id, .. } => {
                    assert_eq!(approval_id, approval.id);
                    closed = true;
                }
                ServerMsg::Event { event } => match event.event {
                    TaskEvent::ApprovalResolved { approved, .. } => refused = !approved,
                    TaskEvent::TaskFinished { .. } => break,
                    _ => {}
                },
                _ => {}
            }
        }
    }
    assert!(closed && refused);

    // Pause, resume and cancel another task.
    drop(s);
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 200, false, 20, 2).await).await;
    let id: TaskId = create(&s.app, "Long.").await.parse().unwrap();
    let mut ws = connect(&s.ws_url()).await;
    send(&mut ws, &subscribe(id, 0)).await;
    let control = |action| ClientMsg::Control {
        task_id: id,
        action,
    };
    let mut kinds = Vec::new();
    loop {
        let Got::Msg(m) = next(&mut ws).await else {
            continue;
        };
        let ServerMsg::Event { event } = *m else {
            continue;
        };
        match &event.event {
            TaskEvent::StepStarted { step: 2 } => {
                send(&mut ws, &control(ControlAction::Pause)).await
            }
            TaskEvent::Paused { .. } => {
                kinds.push("paused");
                send(&mut ws, &control(ControlAction::Resume)).await;
            }
            TaskEvent::Resumed { .. } => {
                kinds.push("resumed");
                send(&mut ws, &control(ControlAction::Cancel)).await;
            }
            TaskEvent::TaskFinished { status, .. } => {
                assert!(format!("{status:?}").contains("Cancelled"), "{status:?}");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(kinds, ["paused", "resumed"]);
    send(&mut ws, &control(ControlAction::Pause)).await;
    loop {
        if let Got::Msg(m) = next(&mut ws).await
            && let ServerMsg::Error { .. } = *m
        {
            break;
        }
    }
    s.stop().await;
}

#[tokio::test]
async fn the_task_list_updates_as_tasks_change() {
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 2, false, 0, 2).await).await;
    let mut ws = connect(&s.ws_url()).await;
    send(&mut ws, &ClientMsg::WatchTasks).await;
    // Let the watch begin before the task is created.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id: TaskId = create(&s.app, "Listed.").await.parse().unwrap();
    let mut states = BTreeSet::new();
    while !states.contains("succeeded") {
        if let Got::Msg(m) = next(&mut ws).await
            && let ServerMsg::Task { task } = *m
            && task.id == id
        {
            states.insert(task.state.as_str().to_owned());
        }
    }
    assert!(states.contains("queued"), "{states:?}");
    s.stop().await;
}

#[tokio::test]
async fn a_socket_from_another_site_is_refused() {
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 0, false, 0, 1).await).await;
    let mut req = s.ws_url().into_client_request().unwrap();
    req.headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    let err = tokio_tungstenite::connect_async(req).await.unwrap_err();
    assert!(err.to_string().contains("403"), "{err}");
    s.stop().await;
}

#[tokio::test]
async fn fifty_subscribers_get_events_within_100_ms() {
    let dir = TempDir::new();
    let s = listen(start(dir.path(), 40, false, 10, 2).await).await;
    let id: TaskId = create(&s.app, "Busy.").await.parse().unwrap();
    let url = s.ws_url();
    let mut clients = Vec::new();
    for _ in 0..50 {
        let url = url.clone();
        clients.push(tokio::spawn(async move {
            let mut ws = connect(&url).await;
            send(&mut ws, &subscribe(id, 0)).await;
            let mut live = false;
            let mut latencies = Vec::new();
            loop {
                let Got::Msg(m) = next(&mut ws).await else {
                    continue;
                };
                match *m {
                    ServerMsg::Replayed { .. } => live = true,
                    ServerMsg::Event { event } => {
                        if live {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap()
                                .as_millis() as u64;
                            latencies.push(now.saturating_sub(event.ts_ms));
                        }
                        if is_finished(&event) {
                            return latencies;
                        }
                    }
                    _ => {}
                }
            }
        }));
    }
    let mut all = Vec::new();
    for c in clients {
        all.extend(c.await.unwrap());
    }
    all.sort_unstable();
    assert!(all.len() > 500, "{} live events", all.len());
    let p95 = all[all.len() * 95 / 100];
    println!(
        "50 subscribers, {} events: p50 {} ms, p95 {p95} ms",
        all.len(),
        all[all.len() / 2]
    );
    assert!(p95 < 100, "p95 {p95} ms");
    s.stop().await;
}
