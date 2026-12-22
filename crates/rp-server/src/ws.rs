//! The WebSocket `/ws`: task events as they happen, the live view, and control.
//!
//! The client sends [`ClientMsg`] as JSON text. The server sends [`ServerMsg`] as JSON text
//! and live-view pictures as binary messages (see [`rp_protocol::decode_frame`]).
//!
//! A subscription first replays the events after `after_seq`, then sends `replayed`, then
//! the live events. If the client reads too slowly it gets `lagged` and should subscribe
//! again from the last `seq` it has: nothing is lost. Pictures are dropped rather than
//! queued when the client is slow.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use futures::{SinkExt as _, StreamExt as _};
use rp_core::TaskId;
use rp_protocol::{ApprovalDecision, ClientMsg, Role, ServerMsg};
use rp_store::Principal;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::AppState;
use crate::auth::{Auth, require};
use crate::hub::{Live, text};

/// Largest message a client may send.
const MAX_CLIENT_MESSAGE: usize = 16 * 1024;
/// Messages waiting to be written to one client.
const OUT_QUEUE: usize = 256;
/// Tasks one connection may follow at once.
const MAX_SUBSCRIPTIONS: usize = 32;
/// Stored events sent per page when replaying a finished task.
const REPLAY_PAGE: u32 = 500;

/// Input events one connection may send a second while it has the browser.
const MAX_INPUT_PER_SEC: u32 = 200;

/// Numbers the connections, so a takeover belongs to one.
static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

pub(crate) async fn upgrade(
    State(state): State<AppState>,
    Auth(p): Auth,
    ws: WebSocketUpgrade,
) -> Response {
    ws.max_message_size(MAX_CLIENT_MESSAGE)
        .max_frame_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| connection(state, p, socket))
}

/// Counts open connections for the metrics.
struct Counted(AppState);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.ws_clients.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Connection {
    state: AppState,
    who: Principal,
    id: u64,
    /// Input events in the current second.
    inputs: (std::time::Instant, u32),
    out: mpsc::Sender<Message>,
    follows: HashMap<TaskId, JoinHandle<()>>,
    watch: Option<JoinHandle<()>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        for (_, h) in self.follows.drain() {
            h.abort();
        }
        if let Some(h) = self.watch.take() {
            h.abort();
        }
    }
}

async fn connection(state: AppState, who: Principal, socket: WebSocket) {
    state.ws_clients.fetch_add(1, Ordering::Relaxed);
    let _counted = Counted(state.clone());
    let (mut sink, mut stream) = socket.split();
    let (out, mut queue) = mpsc::channel::<Message>(OUT_QUEUE);
    let writer = tokio::spawn(async move {
        while let Some(msg) = queue.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let mut conn = Connection {
        state,
        who,
        id: NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed),
        inputs: (std::time::Instant::now(), 0),
        out,
        follows: HashMap::new(),
        watch: None,
    };
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(t) => match serde_json::from_str::<ClientMsg>(t.as_str()) {
                Ok(m) => conn.handle(m).await,
                Err(e) => conn.error(format!("bad message: {e}")).await,
            },
            Message::Binary(_) => conn.error("binary messages are not accepted".into()).await,
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => {}
        }
        if conn.out.is_closed() {
            break;
        }
    }
    // A takeover ends with the connection that holds it.
    conn.state.runner.release(conn.id).await;
    drop(conn);
    // The writer ends once every sender (the follow tasks too) is gone.
    let _ = writer.await;
}

impl Connection {
    async fn error(&self, message: String) {
        let _ = self.out.send(text(&ServerMsg::Error { message })).await;
    }

    async fn handle(&mut self, msg: ClientMsg) {
        match msg {
            ClientMsg::Subscribe { task_id, after_seq } => {
                self.follows.retain(|_, h| !h.is_finished());
                if let Some(old) = self.follows.remove(&task_id) {
                    old.abort();
                } else if self.follows.len() >= MAX_SUBSCRIPTIONS {
                    self.error(format!("at most {MAX_SUBSCRIPTIONS} subscriptions"))
                        .await;
                    return;
                }
                let h = tokio::spawn(follow(
                    self.state.clone(),
                    task_id,
                    after_seq,
                    self.out.clone(),
                ));
                self.follows.insert(task_id, h);
            }
            ClientMsg::Unsubscribe { task_id } => {
                if let Some(h) = self.follows.remove(&task_id) {
                    h.abort();
                }
            }
            ClientMsg::WatchTasks => {
                if self.watch.is_none() {
                    let rx = self.state.hub.global();
                    self.watch = Some(tokio::spawn(watch_tasks(rx, self.out.clone())));
                }
            }
            ClientMsg::Control { task_id, action } => {
                if let Err(e) =
                    crate::routes::control(&self.state, &self.who, task_id, action).await
                {
                    self.error(e.to_string()).await;
                }
            }
            ClientMsg::Approve {
                task_id,
                approval_id,
                approve,
                value,
                note,
            } => {
                let d = ApprovalDecision {
                    approve,
                    value,
                    note,
                };
                match crate::routes::decide_approval(
                    &self.state,
                    &self.who,
                    task_id,
                    &approval_id,
                    d,
                ) {
                    Ok(()) => {}
                    Err(crate::ApiError::NotFound) => {
                        self.error(format!("no pending approval `{approval_id}`"))
                            .await;
                    }
                    Err(e) => self.error(e.to_string()).await,
                }
            }
            ClientMsg::Takeover { task_id, active } => {
                let done = match require(&self.who, Role::Operator) {
                    Err(e) => Err(e),
                    Ok(()) if active => {
                        self.state
                            .runner
                            .take_over(task_id, self.id, &self.who.actor())
                            .await
                    }
                    Ok(()) => {
                        let force = self.who.role.allows(Role::Admin);
                        self.state.runner.hand_back(task_id, self.id, force).await
                    }
                };
                if let Err(e) = done {
                    self.error(e.to_string()).await;
                }
            }
            ClientMsg::Input { task_id, input } => {
                let now = std::time::Instant::now();
                if now.duration_since(self.inputs.0) >= std::time::Duration::from_secs(1) {
                    self.inputs = (now, 0);
                }
                self.inputs.1 += 1;
                if self.inputs.1 > MAX_INPUT_PER_SEC {
                    // Dropped silently: a flood of mouse moves is not worth an error each.
                    return;
                }
                if let Err(e) = self.state.runner.input(task_id, self.id, &input).await {
                    self.error(e.to_string()).await;
                }
            }
        }
    }
}

async fn watch_tasks(mut rx: broadcast::Receiver<Message>, out: mpsc::Sender<Message>) {
    loop {
        match rx.recv().await {
            Ok(m) => {
                if out.send(m).await.is_err() {
                    return;
                }
            }
            // The list is refreshed by the next update; a slow client only misses some.
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Sends a task's events (replay, then live), its pictures and its marks.
async fn follow(state: AppState, task_id: TaskId, after_seq: u64, out: mpsc::Sender<Message>) {
    let send = |m: ServerMsg| {
        let out = out.clone();
        async move { out.send(text(&m)).await.is_ok() }
    };
    let Some(ch) = state.hub.channel(task_id) else {
        // Finished (or unknown): everything is in the store.
        match replay_stored(&state, task_id, after_seq, &out).await {
            Ok(Some(last_seq)) => {
                send(ServerMsg::Replayed { task_id, last_seq }).await;
            }
            Ok(None) => {
                send(ServerMsg::Error {
                    message: format!("no task {task_id}"),
                })
                .await;
            }
            Err(e) => {
                tracing::error!("replay of {task_id}: {e}");
                send(ServerMsg::Error {
                    message: "could not read the task's events".into(),
                })
                .await;
            }
        }
        return;
    };

    let (past, ended, mut rx) = ch.subscribe(after_seq);
    let mut last_seq = after_seq;
    for event in past {
        last_seq = event.seq;
        if !send(ServerMsg::Event { event }).await {
            return;
        }
    }
    if !send(ServerMsg::Replayed { task_id, last_seq }).await {
        return;
    }
    if ended {
        return;
    }
    for approval in state.approvals.list(task_id) {
        send(ServerMsg::Approval { task_id, approval }).await;
    }
    if let Some(by) = state.runner.takeover_holder(task_id) {
        send(ServerMsg::Takeover {
            task_id,
            active: true,
            by: Some(by),
        })
        .await;
    }

    let mut frames = ch.frames.subscribe();
    let mut marks = ch.marks.subscribe();
    let current = frames.borrow_and_update().clone();
    if let Some(jpeg) = current {
        let _ = out.try_send(Message::Binary(jpeg));
    }
    let highlight = *marks.borrow_and_update();
    if highlight.is_some() {
        send(ServerMsg::Highlight { task_id, highlight }).await;
    }
    drop(ch);

    loop {
        tokio::select! {
            biased;
            live = rx.recv() => match live {
                Ok(Live::Msg(m)) => {
                    if out.send(m).await.is_err() {
                        return;
                    }
                }
                Ok(Live::End) | Err(broadcast::error::RecvError::Closed) => return,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    send(ServerMsg::Lagged { task_id }).await;
                    return;
                }
            },
            changed = marks.changed() => {
                if changed.is_err() {
                    return;
                }
                let highlight = *marks.borrow_and_update();
                if !send(ServerMsg::Highlight { task_id, highlight }).await {
                    return;
                }
            }
            changed = frames.changed() => {
                if changed.is_err() {
                    return;
                }
                let frame = frames.borrow_and_update().clone();
                if let Some(jpeg) = frame {
                    // A slow client skips pictures; the next one replaces this anyway.
                    match out.try_send(Message::Binary(jpeg)) {
                        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => return,
                    }
                }
            }
        }
    }
}

/// Sends the stored events of a task; the last `seq` sent, or `None` for an unknown task.
async fn replay_stored(
    state: &AppState,
    task_id: TaskId,
    after_seq: u64,
    out: &mpsc::Sender<Message>,
) -> Result<Option<u64>, rp_store::StoreError> {
    if state.store.task(task_id).await?.is_none() {
        return Ok(None);
    }
    let mut last = after_seq;
    loop {
        let page = state.store.events(task_id, last, REPLAY_PAGE).await?;
        let full = page.len() == REPLAY_PAGE as usize;
        for event in page {
            last = event.seq;
            if out.send(text(&ServerMsg::Event { event })).await.is_err() {
                return Ok(Some(last));
            }
        }
        if !full {
            return Ok(Some(last));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use async_trait::async_trait;
    use rp_browser::SessionOptions;
    use rp_core::{EventEnvelope, Limits, TaskEvent, TaskSpec};
    use rp_store::Store;

    use super::*;
    use crate::approvals::Approvals;
    use crate::hub::Hub;
    use crate::runner::{BrowserSource, LlmChoice, LlmSource, Runner, TaskBrowser};
    use crate::{AppState, ServerConfig};

    struct Nothing;

    impl LlmSource for Nothing {
        fn choose(&self, _: &str) -> Result<LlmChoice, String> {
            Err("none".into())
        }
    }

    #[async_trait]
    impl BrowserSource for Nothing {
        async fn open(&self, _: SessionOptions) -> Result<Box<dyn TaskBrowser>, String> {
            Err("none".into())
        }
    }

    async fn state() -> AppState {
        let dir = std::env::temp_dir().join(format!("rp-ws-unit-{}", TaskId::new()));
        let store = Store::open_in_memory(dir.join("artifacts")).await.unwrap();
        let hub = Hub::start(store.clone(), dir.join("runs"));
        let approvals = Arc::new(Approvals::default());
        let config = Arc::new(ServerConfig::new(dir.clone()));
        let runner = Arc::new(Runner::new(
            store.clone(),
            Arc::clone(&hub),
            Arc::clone(&approvals),
            Arc::new(Nothing),
            Arc::new(Nothing),
            dir.join("runs"),
            Arc::clone(&config),
        ));
        AppState {
            limits: Arc::new(crate::rate::Limits::new(&config.rate)),
            config,
            store,
            hub,
            runner,
            approvals,
            ws_clients: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn parse(m: &Message) -> ServerMsg {
        match m {
            Message::Text(t) => serde_json::from_str(t.as_str()).unwrap(),
            other => panic!("not text: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_slow_subscriber_is_told_it_lagged() {
        let state = state().await;
        let id = TaskId::new();
        let spec = TaskSpec {
            prompt: "x".into(),
            start_url: None,
            limits: Limits {
                max_steps: 1,
                max_duration: Duration::from_secs(1),
                max_cost_usd: 1.0,
            },
            policy_profile: "default".into(),
            model_profile: "default".into(),
        };
        state.store.create_task(id, &spec, 1).await.unwrap();
        state.hub.open(id);
        let (out, mut rx) = mpsc::channel(4);
        tokio::spawn(follow(state.clone(), id, 0, out));
        assert!(matches!(
            parse(&rx.recv().await.unwrap()),
            ServerMsg::Replayed { last_seq: 0, .. }
        ));

        // The client reads nothing while far more events arrive than the channel holds.
        for seq in 1..=1200 {
            state.hub.publish(&EventEnvelope {
                task_id: id,
                seq,
                ts_ms: seq,
                event: TaskEvent::Thought {
                    step: 1,
                    text: "…".into(),
                },
            });
        }
        let mut got = Vec::new();
        while let Some(m) = rx.recv().await {
            got.push(parse(&m));
        }
        assert_eq!(got.last(), Some(&ServerMsg::Lagged { task_id: id }));
        // Subscribing again from the last event seen gets the rest.
        let (out, mut rx) = mpsc::channel(2000);
        tokio::spawn(follow(state.clone(), id, 0, out));
        let mut seqs = Vec::new();
        while let Some(m) = rx.recv().await {
            match parse(&m) {
                ServerMsg::Event { event } => seqs.push(event.seq),
                ServerMsg::Replayed { .. } => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(seqs, (1..=1200).collect::<Vec<_>>());
    }
}
