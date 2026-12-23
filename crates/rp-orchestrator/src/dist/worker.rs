//! A worker: takes jobs from the queue, runs them in its browsers and sends everything back
//! to the coordinator. It keeps nothing: a task it was running goes on elsewhere from its
//! checkpoint if the worker dies, and its trace folder is removed when the task ends.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt as _;
use rp_agent::{
    AcceptAll, AgentDeps, ControlState, EventSink, Judge, LlmJudge, TaskControl, TraceWriter,
    resume_task, run_task_after,
};
use rp_browser::SessionOptions;
use rp_core::{
    ApprovalAnswer, ApprovalRequest, Approver, EventEnvelope, Secrets, TaskEvent, TaskId,
};
use rp_policy::{PolicyConfig, RulePolicy};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use super::{
    Cluster, JobDelivery, NatsCheckpointer, PROGRESS_EVERY, Result, WorkerInfo, WorkerMsg,
    checkpoint::CheckpointKey,
};
use crate::runtime::{BrowserSource, LlmSource};

/// Events sent in one message at most.
const EVENT_BATCH: usize = 200;
/// How long a message to the coordinator is retried before it is dropped.
const PUBLISH_PATIENCE: Duration = Duration::from_secs(300);

/// A task in the background that stops when its handle is dropped: when a job's future is
/// dropped (the worker stops it), nothing it started goes on renewing leases or sending.
struct Background(tokio::task::JoinHandle<()>);

impl Background {
    fn spawn(work: impl std::future::Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(work))
    }

    fn abort(&self) {
        self.0.abort();
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct WorkerConfig {
    /// Unique in the cluster (the pod name).
    pub id: String,
    /// Tasks at once.
    pub slots: usize,
    /// Traces of the running tasks (removed when each ends).
    pub runs_dir: PathBuf,
    /// How long an action waits for a user's approval.
    pub approval_timeout: Duration,
    /// Workers a task may be given to before it is given up.
    pub max_attempts: u64,
    pub checkpoint_key: Option<CheckpointKey>,
    pub secrets: Option<Arc<dyn Secrets>>,
    pub version: String,
}

impl std::fmt::Debug for WorkerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerConfig")
            .field("id", &self.id)
            .field("slots", &self.slots)
            .field("runs_dir", &self.runs_dir)
            .field("approval_timeout", &self.approval_timeout)
            .field("max_attempts", &self.max_attempts)
            .field("checkpoint_key", &self.checkpoint_key.is_some())
            .field("secrets", &self.secrets.is_some())
            .finish_non_exhaustive()
    }
}

/// How a job ended on this worker.
enum Outcome {
    /// The run ended (whatever its status): the job is done.
    Done,
    /// The task cannot run: the coordinator is told and the job is done.
    GiveUp(String),
    /// Another worker has the task now.
    LostLease,
    /// This worker cannot run it now (no browser): another may, after `0`.
    GiveBack(Duration),
}

/// A task this worker runs.
struct Running {
    delivery: Arc<JobDelivery>,
    /// Its events not yet sent, which go out before the task is handed over.
    sink: Option<Arc<BusSink>>,
}

pub struct Worker {
    cluster: Cluster,
    llm: Arc<dyn LlmSource>,
    browsers: Arc<dyn BrowserSource>,
    config: WorkerConfig,
    running: Mutex<HashMap<TaskId, Running>>,
    draining: AtomicBool,
    started_ms: u64,
}

impl Worker {
    #[must_use]
    pub fn new(
        cluster: Cluster,
        llm: Arc<dyn LlmSource>,
        browsers: Arc<dyn BrowserSource>,
        config: WorkerConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            cluster,
            llm,
            browsers,
            config,
            running: Mutex::new(HashMap::new()),
            draining: AtomicBool::new(false),
            started_ms: now_ms(),
        })
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<TaskId, Running>> {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What the worker is doing now (as in its heartbeat).
    #[must_use]
    pub fn info(&self) -> WorkerInfo {
        WorkerInfo {
            id: self.config.id.clone(),
            host: std::env::var("HOSTNAME").unwrap_or_default(),
            version: self.config.version.clone(),
            slots: self.config.slots,
            running: self.running().keys().copied().collect(),
            draining: self.draining.load(Ordering::SeqCst),
            started_ms: self.started_ms,
            seen_ms: now_ms(),
        }
    }

    async fn beat(&self) {
        if let Err(e) = self.cluster.heartbeat(&self.info()).await {
            tracing::warn!("heartbeat: {e}");
        }
    }

    /// Takes jobs until `stop` completes; then takes no more, waits up to `grace` for the
    /// running ones, and hands the rest to other workers (they resume from the checkpoints).
    pub async fn run(
        self: Arc<Self>,
        stop: impl std::future::Future<Output = ()>,
        grace: Duration,
    ) -> Result<()> {
        let slots = Arc::new(Semaphore::new(self.config.slots.max(1)));
        let mut jobs = JoinSet::new();
        let heart = {
            let me = Arc::clone(&self);
            Background::spawn(async move {
                let mut tick = tokio::time::interval(PROGRESS_EVERY);
                loop {
                    tick.tick().await;
                    me.beat().await;
                }
            })
        };
        tracing::info!(worker = %self.config.id, slots = self.config.slots, "worker started");
        tokio::pin!(stop);
        loop {
            while jobs.try_join_next().is_some() {}
            let permit = tokio::select! {
                () = &mut stop => break,
                p = Arc::clone(&slots).acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => break,
                },
            };
            let next = tokio::select! {
                () = &mut stop => break,
                j = self.cluster.next_job(Duration::from_secs(5)) => j,
            };
            match next {
                Ok(Some(delivery)) => {
                    let me = Arc::clone(&self);
                    jobs.spawn(async move {
                        me.run_job(Arc::new(delivery)).await;
                        drop(permit);
                    });
                }
                Ok(None) => drop(permit),
                Err(e) => {
                    drop(permit);
                    tracing::warn!("taking a job: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }

        // Draining.
        self.draining.store(true, Ordering::SeqCst);
        self.beat().await;
        let left = jobs.len();
        if left > 0 {
            tracing::info!(
                "draining: waiting up to {}s for {left} task(s)",
                grace.as_secs()
            );
        }
        let waited =
            tokio::time::timeout(grace, async { while jobs.join_next().await.is_some() {} }).await;
        if waited.is_err() {
            jobs.abort_all();
            while jobs.join_next().await.is_some() {}
            let handed: Vec<(TaskId, Running)> = self.running().drain().collect();
            for (task, run) in handed {
                // The next worker numbers its events after the last one sent.
                if let Some(sink) = run.sink
                    && tokio::time::timeout(Duration::from_secs(30), sink.finish())
                        .await
                        .is_err()
                {
                    tracing::warn!(%task, "some events could not be sent before the handover");
                }
                // Free the task at once rather than after the lease and the ack wait run out.
                let _ = self.cluster.drop_lease(task).await;
                let _ = run.delivery.retry_later(Duration::ZERO).await;
                tracing::info!(%task, "handed to another worker");
            }
        }
        heart.abort();
        let _ = self.cluster.forget_worker(&self.config.id).await;
        let _ = self.cluster.flush().await;
        tracing::info!(worker = %self.config.id, "worker stopped");
        Ok(())
    }

    async fn run_job(self: Arc<Self>, delivery: Arc<JobDelivery>) {
        let task = delivery.job.task_id;
        match self.cluster.has_ended(task).await {
            Ok(true) => {
                // A copy of a job that already ran.
                let _ = delivery.ack().await;
                return;
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(%task, "checking the task: {e}");
                let _ = delivery.retry_later(Duration::from_secs(5)).await;
                return;
            }
        }
        if delivery.attempt > self.config.max_attempts {
            let detail = format!(
                "the task was given to {} workers without finishing",
                self.config.max_attempts
            );
            self.give_up(task, &delivery, detail).await;
            return;
        }
        let revision = match self.cluster.take_lease(task, &self.config.id).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                // Still held by a worker that is alive, or that died less than a lease ago.
                let _ = delivery.retry_later(PROGRESS_EVERY).await;
                return;
            }
            Err(e) => {
                tracing::warn!(%task, "taking the lease: {e}");
                let _ = delivery.retry_later(Duration::from_secs(5)).await;
                return;
            }
        };
        self.running().insert(
            task,
            Running {
                delivery: Arc::clone(&delivery),
                sink: None,
            },
        );
        tracing::info!(%task, attempt = delivery.attempt, "task taken");

        // Progress and the lease, until the run ends or the lease is lost.
        let (lost_tx, lost_rx) = tokio::sync::oneshot::channel::<()>();
        let keeper = {
            let cluster = self.cluster.clone();
            let progress = delivery.progress_handle();
            let id = self.config.id.clone();
            Background::spawn(async move {
                let mut revision = revision;
                let mut tick = tokio::time::interval(PROGRESS_EVERY);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    if let Err(e) = progress.progress().await {
                        tracing::warn!(%task, "job progress: {e}");
                    }
                    match cluster.renew_lease(task, &id, revision).await {
                        Ok(r) => revision = r,
                        Err(e) => {
                            tracing::error!(%task, "the lease is lost: {e}");
                            let _ = lost_tx.send(());
                            return;
                        }
                    }
                }
            })
        };

        let span = tracing::info_span!(
            "task.run",
            task = %task,
            attempt = delivery.attempt,
            worker = %self.config.id
        );
        if let Some(parent) = &delivery.job.traceparent {
            super::trace_context::adopt(&span, parent);
        }
        let outcome = tokio::select! {
            o = tracing::Instrument::instrument(self.execute(task, &delivery.job.spec), span) => o,
            _ = lost_rx => Outcome::LostLease,
        };
        keeper.abort();
        self.running().remove(&task);
        match outcome {
            Outcome::Done => {
                let _ = self.cluster.drop_lease(task).await;
                if let Err(e) = delivery.ack().await {
                    tracing::warn!(%task, "acknowledging the job: {e}");
                }
                tracing::info!(%task, "task done");
            }
            Outcome::GiveUp(detail) => self.give_up(task, &delivery, detail).await,
            Outcome::GiveBack(delay) => {
                let _ = self.cluster.drop_lease(task).await;
                let _ = delivery.retry_later(delay).await;
            }
            Outcome::LostLease => {}
        }
    }

    async fn give_up(&self, task: TaskId, delivery: &JobDelivery, detail: String) {
        tracing::error!(%task, "giving the task up: {detail}");
        let _ = publish_patiently(&self.cluster, task, &WorkerMsg::Abandoned { detail }).await;
        let _ = self.cluster.drop_lease(task).await;
        let _ = delivery.ack().await;
    }

    async fn execute(&self, task: TaskId, spec: &rp_core::TaskSpec) -> Outcome {
        let wanted = match self.cluster.control(task).await {
            Ok(s) => s,
            Err(e) => return Outcome::GiveUp(format!("reading the task's control: {e}")),
        };
        let (checkpoint, checkpointer) = match NatsCheckpointer::load(
            self.cluster.clone(),
            task,
            self.config.checkpoint_key.clone(),
        )
        .await
        {
            Ok(c) => c,
            // Starting over would repeat what the task already did.
            Err(e) => return Outcome::GiveUp(format!("its checkpoint cannot be read: {e}")),
        };
        let after_seq = match self.cluster.last_seq(task).await {
            Ok(s) => s,
            Err(e) => return Outcome::GiveUp(format!("reading its events: {e}")),
        };
        if wanted == ControlState::Cancel && checkpoint.is_none() && after_seq == 0 {
            // Cancelled before it started: the coordinator has already ended it.
            return Outcome::Done;
        }
        let choice = match self.llm.choose(&spec.model_profile) {
            Ok(c) => c,
            Err(e) => return Outcome::GiveUp(format!("model profile: {e}")),
        };
        let policy = match PolicyConfig::load(&spec.policy_profile) {
            Ok(p) => p,
            Err(e) => return Outcome::GiveUp(format!("policy profile: {e}")),
        };
        let trace = match TraceWriter::create(&self.config.runs_dir, task) {
            Ok(t) => Arc::new(t),
            Err(e) => return Outcome::GiveUp(format!("trace folder: {e}")),
        };
        let trace_dir = trace.dir().to_path_buf();

        let control = Arc::new(TaskControl::new());
        apply(&control, wanted);
        let watcher = match self.cluster.watch_control(task).await {
            Ok(changes) => {
                let control = Arc::clone(&control);
                Some(Background::spawn(async move {
                    let mut changes = std::pin::pin!(changes);
                    while let Some(s) = changes.next().await {
                        apply(&control, s);
                    }
                }))
            }
            Err(e) => {
                tracing::warn!(%task, "watching the task's control: {e}");
                None
            }
        };

        let mut features = choice.features.clone();
        if features.secrets.is_none() {
            features.secrets.clone_from(&self.config.secrets);
        }
        let approver = Arc::new(BusApprover {
            cluster: self.cluster.clone(),
            task,
            timeout: self.config.approval_timeout + Duration::from_secs(30),
        });
        let opened = self
            .browsers
            .open(SessionOptions {
                policy: Arc::new(RulePolicy::new(policy)),
                approver,
                download_dir: trace_dir.join("downloads"),
                features,
            })
            .await;
        let mut browser = match opened {
            Ok(b) => b,
            Err(e) => {
                if let Some(w) = watcher {
                    w.abort();
                }
                remove_dir(&trace_dir);
                // Another worker may have a browser: give the job back rather than up.
                tracing::error!(%task, "could not open a browser: {e}");
                return Outcome::GiveBack(PROGRESS_EVERY);
            }
        };
        let frames = browser.live_view().await.map(|view| {
            let cluster = self.cluster.clone();
            let mut frames = view.frames;
            Background::spawn(async move {
                while frames.changed().await.is_ok() {
                    let frame = frames.borrow_and_update().clone();
                    if let Some(f) = frame {
                        let _ = cluster.publish_frame(task, f.jpeg.to_vec()).await;
                    }
                }
            })
        });

        let sink = BusSink::start(self.cluster.clone(), task, trace_dir.clone());
        if let Some(r) = self.running().get_mut(&task) {
            r.sink = Some(Arc::clone(&sink));
        }
        let judge: Arc<dyn Judge> = match choice.judge {
            Some(settings) => Arc::new(LlmJudge {
                llm: Arc::clone(&choice.provider),
                settings,
            }),
            None => Arc::new(AcceptAll),
        };
        let checkpointer = Arc::new(checkpointer);
        let mut options = choice.options;
        options.checkpointer = Some(Arc::new(AfterEvents {
            sink: Arc::clone(&sink),
            inner: Arc::clone(&checkpointer),
        }));
        let deps = AgentDeps {
            llm: choice.provider,
            actor: choice.actor,
            judge,
            human: None,
            sinks: vec![
                trace.clone() as Arc<dyn EventSink>,
                Arc::clone(&sink) as Arc<dyn EventSink>,
            ],
            trace: Some(trace),
            control: Some(control),
            options,
        };
        let result = match checkpoint {
            Some(cp) => {
                tracing::info!(%task, step = cp.step, "resuming from the checkpoint");
                resume_task(cp, after_seq, &mut *browser, &deps).await
            }
            None => run_task_after(task, spec, after_seq, &mut *browser, &deps).await,
        };
        tracing::info!(%task, status = ?result.status, steps = result.steps, "run ended");
        drop(deps);
        sink.finish().await;
        if let Some(f) = frames {
            f.abort();
        }
        if let Some(w) = watcher {
            w.abort();
        }
        browser.close().await;
        if let Err(e) = checkpointer.delete().await {
            tracing::warn!(%task, "removing the checkpoint: {e}");
        }
        remove_dir(&trace_dir);
        Outcome::Done
    }
}

fn remove_dir(dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("removing {}: {e}", dir.display());
    }
}

/// Mirrors the state the user wants on the run's control.
fn apply(control: &TaskControl, state: ControlState) {
    match state {
        ControlState::Run => {
            control.resume();
        }
        ControlState::Pause => {
            control.pause();
        }
        ControlState::Cancel => control.cancel(),
        // Takeover needs the browser on the user's side: not in cluster mode.
        ControlState::Takeover => {}
    }
}

/// Sends a message, retrying while NATS is away.
async fn publish_patiently(cluster: &Cluster, task: TaskId, msg: &WorkerMsg) -> Result<()> {
    let started = tokio::time::Instant::now();
    let mut delay = Duration::from_millis(100);
    loop {
        match cluster.publish(task, msg).await {
            Ok(()) => return Ok(()),
            Err(e) if started.elapsed() < PUBLISH_PATIENCE => {
                tracing::warn!(%task, "sending to the coordinator: {e}; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(5));
            }
            Err(e) => {
                tracing::error!(%task, "a message to the coordinator is lost: {e}");
                return Err(e);
            }
        }
    }
}

/// Sends a run's events (and the screenshots they name) to the coordinator, in order.
struct BusSink {
    tx: Mutex<Option<mpsc::UnboundedSender<EventEnvelope>>>,
    pump: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Events emitted, and events sent (or given up on).
    emitted: std::sync::atomic::AtomicU64,
    sent: Arc<tokio::sync::watch::Sender<u64>>,
}

impl BusSink {
    fn start(cluster: Cluster, task: TaskId, trace_dir: PathBuf) -> Arc<Self> {
        let (tx, mut rx) = mpsc::unbounded_channel::<EventEnvelope>();
        let sent = Arc::new(tokio::sync::watch::Sender::new(0u64));
        let counter = Arc::clone(&sent);
        let pump = tokio::spawn(async move {
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                while batch.len() < EVENT_BATCH {
                    match rx.try_recv() {
                        Ok(e) => batch.push(e),
                        Err(_) => break,
                    }
                }
                // Each message below the servers' limit, whatever the events hold.
                let limit = cluster.max_payload().saturating_sub(4096).max(64 * 1024);
                // The pictures first: the coordinator stores each with the event naming it.
                for e in &batch {
                    let Some((step, name)) = screenshot_name(e) else {
                        continue;
                    };
                    let path = trace_dir.join("screenshots").join(&name);
                    match tokio::fs::read(&path).await {
                        // Sent in base64: a third larger.
                        Ok(jpeg) if jpeg.len().div_ceil(3) * 4 > limit => tracing::warn!(
                            %task,
                            "{name} ({} KB) is over the NATS message limit: not sent (raise \
                             the servers' max_payload)",
                            jpeg.len() / 1024
                        ),
                        Ok(jpeg) => {
                            let msg = WorkerMsg::Screenshot { step, name, jpeg };
                            let _ = publish_patiently(&cluster, task, &msg).await;
                        }
                        Err(e) => tracing::warn!("reading {}: {e}", path.display()),
                    }
                }
                for events in split_by_size(batch, limit) {
                    let n = events.len() as u64;
                    let _ = publish_patiently(&cluster, task, &WorkerMsg::Events { events }).await;
                    counter.send_modify(|s| *s += n);
                }
            }
        });
        Arc::new(Self {
            tx: Mutex::new(Some(tx)),
            pump: tokio::sync::Mutex::new(Some(pump)),
            emitted: std::sync::atomic::AtomicU64::new(0),
            sent,
        })
    }

    /// Waits until the events emitted so far are sent (at most `wait`).
    async fn flush(&self, wait: Duration) -> bool {
        let target = self.emitted.load(Ordering::SeqCst);
        let mut rx = self.sent.subscribe();
        tokio::time::timeout(wait, async move {
            let _ = rx.wait_for(|s| *s >= target).await;
        })
        .await
        .is_ok()
    }

    /// Waits until every event emitted so far is sent, then stops.
    async fn finish(&self) {
        self.tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(p) = self.pump.lock().await.take() {
            let _ = p.await;
        }
    }
}

impl Drop for BusSink {
    /// A run stopped without [`BusSink::finish`]: what is not sent yet is dropped, as if
    /// the worker had died (the next worker numbers its events after the last one sent).
    fn drop(&mut self) {
        if let Ok(mut pump) = self.pump.try_lock()
            && let Some(p) = pump.take()
        {
            p.abort();
        }
    }
}

impl EventSink for BusSink {
    fn emit(&self, event: &EventEnvelope) {
        if let Some(tx) = self
            .tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            self.emitted.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(event.clone());
        }
    }
}

/// Splits events into lists whose JSON stays below `limit` bytes. An event larger than that
/// alone (it should not happen: tool outputs are cut short) is replaced by a note, or for
/// the end of the task, its answer is cut.
fn split_by_size(events: Vec<EventEnvelope>, limit: usize) -> Vec<Vec<EventEnvelope>> {
    let mut out = Vec::new();
    let mut current = Vec::new();
    let mut size = 0;
    for mut e in events {
        let mut len = serde_json::to_vec(&e).map_or(0, |v| v.len()) + 1;
        if len > limit {
            tracing::error!(task = %e.task_id, seq = e.seq, bytes = len, "an event is too large to send");
            let note = format!("[event {} was too large to send ({len} bytes)]", e.seq);
            match &mut e.event {
                // The end must arrive: only its answer is cut.
                TaskEvent::TaskFinished { answer, .. } => {
                    if let Some(a) = answer.as_mut() {
                        let keep: String = a.chars().take(limit / 8).collect();
                        *a = format!("{keep}… {note}");
                    }
                }
                other => {
                    *other = TaskEvent::SystemHint {
                        step: 0,
                        text: note,
                    };
                }
            }
            len = serde_json::to_vec(&e).map_or(0, |v| v.len()) + 1;
        }
        if size + len > limit && !current.is_empty() {
            out.push(std::mem::take(&mut current));
            size = 0;
        }
        size += len;
        current.push(e);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// The step and file name of an `Observation`'s screenshot, if its path is one the trace
/// writes (`screenshots/step_NNN.jpg`).
#[must_use]
pub fn screenshot_name(env: &EventEnvelope) -> Option<(u32, String)> {
    let TaskEvent::Observation {
        step,
        screenshot: Some(rel),
        ..
    } = &env.event
    else {
        return None;
    };
    let name = rel.strip_prefix("screenshots/")?;
    safe_screenshot_name(name).then(|| (*step, name.to_owned()))
}

/// Whether `name` is a screenshot file name the trace writes (and nothing that leaves its
/// folder).
#[must_use]
pub fn safe_screenshot_name(name: &str) -> bool {
    name.starts_with("step_")
        && name.ends_with(".jpg")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && !name.contains("..")
}

/// Saves a checkpoint once the events before it are sent, so the worker that goes on from it
/// numbers its events right after the last one the coordinator has (no gap, no repeat).
struct AfterEvents {
    sink: Arc<BusSink>,
    inner: Arc<NatsCheckpointer>,
}

#[async_trait]
impl rp_agent::Checkpointer for AfterEvents {
    async fn save(&self, checkpoint: &rp_agent::Checkpoint) -> std::result::Result<(), String> {
        if !self.sink.flush(PUBLISH_PATIENCE).await {
            return Err("the events before it could not be sent".into());
        }
        self.inner.save(checkpoint).await
    }
}

/// Asks the coordinator, which shows the approval to the users.
struct BusApprover {
    cluster: Cluster,
    task: TaskId,
    timeout: Duration,
}

#[async_trait]
impl Approver for BusApprover {
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalAnswer {
        match self
            .cluster
            .ask_approval(self.task, request, self.timeout)
            .await
        {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(task = %self.task, "asking for approval: {e}");
                ApprovalAnswer {
                    approved: false,
                    value: None,
                    note: Some(
                        "No one could be asked to approve this action (the coordinator did not \
                         answer), so it was not done."
                            .into(),
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_trace_screenshots_are_sent() {
        let id = TaskId::new();
        let obs = |shot: &str| EventEnvelope {
            task_id: id,
            seq: 1,
            ts_ms: 0,
            event: TaskEvent::Observation {
                step: 2,
                url: String::new(),
                title: String::new(),
                screenshot: Some(shot.into()),
            },
        };
        assert_eq!(
            screenshot_name(&obs("screenshots/step_002.jpg")),
            Some((2, "step_002.jpg".to_owned()))
        );
        assert_eq!(screenshot_name(&obs("screenshots/../../etc/passwd")), None);
        assert_eq!(screenshot_name(&obs("/etc/passwd")), None);
        assert!(!safe_screenshot_name("step_1/../x.jpg"));
    }

    #[test]
    fn events_are_split_below_the_message_limit() {
        let id = TaskId::new();
        let event = |seq, text: &str| EventEnvelope {
            task_id: id,
            seq,
            ts_ms: 0,
            event: TaskEvent::SystemHint {
                step: 1,
                text: text.into(),
            },
        };
        let big = "x".repeat(400);
        let events: Vec<_> = (1..=10).map(|i| event(i, &big)).collect();
        let parts = split_by_size(events, 1000);
        assert!(parts.len() >= 5, "{}", parts.len());
        let seqs: Vec<u64> = parts.iter().flatten().map(|e| e.seq).collect();
        assert_eq!(seqs, (1..=10).collect::<Vec<_>>(), "in order, none lost");
        for p in &parts {
            assert!(serde_json::to_vec(p).unwrap().len() <= 1000);
        }
        let huge = split_by_size(vec![event(1, &"y".repeat(5000))], 1000);
        assert_eq!(huge.len(), 1);
        assert!(
            matches!(&huge[0][0].event, TaskEvent::SystemHint { text, .. } if text.contains("too large"))
        );
    }
}
