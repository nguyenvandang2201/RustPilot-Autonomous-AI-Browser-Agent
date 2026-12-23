//! Fan-out of task events to WebSocket clients, and batched writes to the store.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, Utf8Bytes};
use rp_core::{EventEnvelope, TaskEvent, TaskId};
use rp_protocol::{Highlight, ServerMsg};
use rp_store::Store;

use crate::metrics::Metrics;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// Messages a subscriber of one task receives in order.
const TASK_CHANNEL: usize = 1024;
/// Task list updates for every client.
const GLOBAL_CHANNEL: usize = 256;
/// The writer stores at most this many events per transaction.
const WRITE_BATCH: usize = 500;

/// A message serialized once for every subscriber.
pub(crate) fn text(msg: &ServerMsg) -> Message {
    let json = serde_json::to_string(msg).unwrap_or_default();
    Message::Text(Utf8Bytes::from(json))
}

/// What a task's subscribers receive.
#[derive(Clone)]
pub(crate) enum Live {
    Msg(Message),
    /// The task has ended and every event is stored: nothing follows.
    End,
}

struct Log {
    events: Vec<EventEnvelope>,
    closed: bool,
}

/// The live state of one task that is queued or running.
pub(crate) struct TaskChannel {
    /// Every event so far: a subscriber gets them first, then the live ones.
    log: Mutex<Log>,
    tx: broadcast::Sender<Live>,
    /// The latest live-view picture, already framed for the socket.
    pub frames: watch::Sender<Option<Bytes>>,
    pub marks: watch::Sender<Option<Highlight>>,
}

impl TaskChannel {
    fn new() -> Self {
        Self {
            log: Mutex::new(Log {
                events: Vec::new(),
                closed: false,
            }),
            tx: broadcast::channel(TASK_CHANNEL).0,
            frames: watch::Sender::new(None),
            marks: watch::Sender::new(None),
        }
    }

    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The events after `after_seq`, whether the task has ended, and a receiver for
    /// everything that follows. All are taken under one lock, so nothing is missed or
    /// sent twice.
    pub fn subscribe(
        &self,
        after_seq: u64,
    ) -> (Vec<EventEnvelope>, bool, broadcast::Receiver<Live>) {
        let log = self.log();
        let past = log
            .events
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect();
        (past, log.closed, self.tx.subscribe())
    }

    pub fn last_seq(&self) -> u64 {
        self.log().events.last().map_or(0, |e| e.seq)
    }

    /// Events after `after_seq`, at most `limit`.
    pub fn events_after(&self, after_seq: u64, limit: usize) -> Vec<EventEnvelope> {
        self.log()
            .events
            .iter()
            .filter(|e| e.seq > after_seq)
            .take(limit)
            .cloned()
            .collect()
    }

    /// Sends a message that is not part of the event log (approvals).
    pub fn notice(&self, msg: &ServerMsg) {
        let _ = self.tx.send(Live::Msg(text(msg)));
    }

    fn end(&self) {
        let mut log = self.log();
        log.closed = true;
        let _ = self.tx.send(Live::End);
    }
}

enum WriteJob {
    Event(Box<EventEnvelope>),
    /// Answered once everything sent before it is stored.
    Flush(oneshot::Sender<()>),
}

pub(crate) struct Hub {
    channels: Mutex<HashMap<TaskId, Arc<TaskChannel>>>,
    global: broadcast::Sender<Message>,
    writer: mpsc::UnboundedSender<WriteJob>,
    pub events_written: Arc<AtomicU64>,
    pub metrics: Metrics,
}

impl Hub {
    /// Starts the writer task, which stores events and screenshots.
    pub fn start(store: Store, runs_dir: PathBuf) -> Arc<Self> {
        let (writer, jobs) = mpsc::unbounded_channel();
        let global = broadcast::channel(GLOBAL_CHANNEL).0;
        let events_written = Arc::new(AtomicU64::new(0));
        tokio::spawn(write_loop(
            store,
            runs_dir,
            jobs,
            global.clone(),
            Arc::clone(&events_written),
        ));
        Arc::new(Self {
            channels: Mutex::new(HashMap::new()),
            global,
            writer,
            events_written,
            metrics: Metrics::new(),
        })
    }

    fn channels(&self) -> std::sync::MutexGuard<'_, HashMap<TaskId, Arc<TaskChannel>>> {
        self.channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn open(&self, task: TaskId) -> Arc<TaskChannel> {
        Arc::clone(
            self.channels()
                .entry(task)
                .or_insert_with(|| Arc::new(TaskChannel::new())),
        )
    }

    pub fn channel(&self, task: TaskId) -> Option<Arc<TaskChannel>> {
        self.channels().get(&task).cloned()
    }

    /// Records an event: live subscribers get it now, the store shortly after.
    pub fn publish(&self, env: &EventEnvelope) {
        self.metrics.event(env, crate::runner::now_ms());
        if let Some(ch) = self.channel(env.task_id) {
            let mut log = ch.log();
            log.events.push(env.clone());
            // Sent under the lock, so a new subscriber gets it either in its replay or live.
            let _ = ch
                .tx
                .send(Live::Msg(text(&ServerMsg::Event { event: env.clone() })));
        }
        let _ = self.writer.send(WriteJob::Event(Box::new(env.clone())));
    }

    /// Waits until every event published so far is stored.
    pub async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        if self.writer.send(WriteJob::Flush(tx)).is_ok() {
            let _ = rx.await;
        }
    }

    /// Ends a task's live channel once its events are stored.
    pub async fn close(&self, task: TaskId) {
        self.flush().await;
        let ch = self.channels().remove(&task);
        if let Some(ch) = ch {
            ch.end();
        }
    }

    pub fn global(&self) -> broadcast::Receiver<Message> {
        self.global.subscribe()
    }

    pub fn announce(&self, msg: &ServerMsg) {
        let _ = self.global.send(text(msg));
    }

    pub fn live_tasks(&self) -> usize {
        self.channels().len()
    }
}

/// The screenshot file of an `Observation`, if its path is one the trace writes.
fn screenshot_file(runs_dir: &std::path::Path, env: &EventEnvelope) -> Option<(u32, PathBuf)> {
    let TaskEvent::Observation {
        step,
        screenshot: Some(rel),
        ..
    } = &env.event
    else {
        return None;
    };
    let name = rel.strip_prefix("screenshots/")?;
    let safe = name.starts_with("step_")
        && name.ends_with(".jpg")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && !name.contains("..");
    safe.then(|| {
        (
            *step,
            runs_dir
                .join(env.task_id.to_string())
                .join("screenshots")
                .join(name),
        )
    })
}

async fn write_loop(
    store: Store,
    runs_dir: PathBuf,
    mut jobs: mpsc::UnboundedReceiver<WriteJob>,
    global: broadcast::Sender<Message>,
    written: Arc<AtomicU64>,
) {
    let mut batch = Vec::new();
    let mut waiting = Vec::new();
    while let Some(first) = jobs.recv().await {
        let mut next = Some(first);
        while let Some(job) = next.take() {
            match job {
                WriteJob::Event(e) => batch.push(*e),
                WriteJob::Flush(tx) => waiting.push(tx),
            }
            if batch.len() >= WRITE_BATCH {
                break;
            }
            next = jobs.try_recv().ok();
        }

        for env in &batch {
            if let Some((step, path)) = screenshot_file(&runs_dir, env) {
                match tokio::fs::read(&path).await {
                    Ok(jpeg) => {
                        let stored = store
                            .put_artifact(Some(env.task_id), "screenshot", "image/jpeg", &jpeg)
                            .await;
                        match stored {
                            Ok(id) => {
                                if let Err(e) = store.set_screenshot(env.task_id, step, &id).await {
                                    tracing::warn!("could not link a screenshot: {e}");
                                }
                            }
                            Err(e) => tracing::warn!("could not store a screenshot: {e}"),
                        }
                    }
                    Err(e) => tracing::warn!("could not read {}: {e}", path.display()),
                }
            }
        }
        let mut attempt = 0;
        while !batch.is_empty() {
            match store.append_events(&batch).await {
                Ok(()) => {
                    written.fetch_add(batch.len() as u64, Ordering::Relaxed);
                    let tasks: BTreeSet<TaskId> = batch.iter().map(|e| e.task_id).collect();
                    batch.clear();
                    for id in tasks {
                        if let Ok(Some((task, _, _))) = store.task(id).await {
                            let _ = global.send(text(&ServerMsg::Task { task }));
                        }
                    }
                }
                Err(e) if attempt < 5 => {
                    attempt += 1;
                    tracing::warn!("could not store events (try {attempt}): {e}");
                    tokio::time::sleep(Duration::from_millis(100 * attempt)).await;
                }
                Err(e) => {
                    tracing::error!(
                        "dropping {} events that could not be stored: {e}",
                        batch.len()
                    );
                    batch.clear();
                }
            }
        }
        for tx in waiting.drain(..) {
            let _ = tx.send(());
        }
    }
}
