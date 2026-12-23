//! Cluster mode (Phase 6): one coordinator (`rustpilot serve --nats …`) and many workers
//! (`rp-worker`), joined by NATS JetStream.
//!
//! - **Jobs**: stream `RP_JOBS` (work queue). A worker takes one job per free slot and sends
//!   "in progress" every [`PROGRESS_EVERY`]; a job not acknowledged within [`ACK_WAIT`] (its
//!   worker died) goes to another worker, which resumes the task from its checkpoint.
//! - **Leases**: KV `rp_leases`, one key per running task with a TTL of [`LEASE_TTL`], so a
//!   task never runs on two workers at once (a job delivered again while its worker still
//!   holds the lease waits).
//! - **Worker messages**: stream `RP_EVENTS`, subjects `rp.ev.<task>` (events),
//!   `rp.shot.<task>` (screenshots) and `rp.end.<task>` (given up). The coordinator reads them
//!   with a durable consumer, stores them and shows them in the UI.
//! - **Control**: KV `rp_control`, the state the user wants (run, pause, cancel) per task.
//! - **Approvals**: request and reply on `rp.approve.<task>`.
//! - **Live view**: `rp.frames.<task>`, not kept.
//! - **Checkpoints**: object store `rp_checkpoints` ([`checkpoint`]).
//! - **Workers**: KV `rp_workers`, a heartbeat per worker with a TTL of [`WORKER_TTL`].
//!
//! The queue has its own asynchronous interface: [`crate::TaskQueue`] is the in-process queue
//! of the supervisor, which a work queue with acknowledgements does not fit.

pub mod checkpoint;
pub mod wire;
pub mod worker;

use std::path::PathBuf;
use std::str::FromStr as _;
use std::time::Duration;

use async_nats::jetstream::{self, consumer, kv, stream};
use async_nats::{HeaderMap, Request};
use bytes::Bytes;
use futures::{Stream, StreamExt as _};
use rp_agent::ControlState;
use rp_core::{ApprovalAnswer, ApprovalRequest, TaskEvent, TaskId};

pub use checkpoint::{CheckpointKey, NatsCheckpointer};
pub use wire::{ApprovalAsk, ApprovalReply, Job, WorkerInfo, WorkerMsg};
pub use worker::{Worker, WorkerConfig, safe_screenshot_name, screenshot_name};

/// How long a worker has to acknowledge a job or say it is still on it.
pub const ACK_WAIT: Duration = Duration::from_secs(30);
/// How often a worker says it is still on a job and renews its lease.
pub const PROGRESS_EVERY: Duration = Duration::from_secs(10);
/// A lease not renewed for this long is gone (its worker died): three renewals missed.
/// With [`ACK_WAIT`], a task whose worker died goes on elsewhere within about 40 s.
pub const LEASE_TTL: Duration = Duration::from_secs(30);
/// A worker not heard from for this long is gone.
pub const WORKER_TTL: Duration = Duration::from_secs(30);

const WORKERS_CONSUMER: &str = "workers";
const COORDINATOR_CONSUMER: &str = "coordinator";

/// The names of the streams, buckets and subjects of one deployment. With a namespace `ns`,
/// streams are `RP_NS_JOBS`, buckets `rp_ns_leases` and subjects `rp.ns.jobs`, so several
/// deployments (or test runs) can share a NATS server.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Names {
    subject: String,
    stream: String,
    bucket: String,
}

impl Names {
    fn new(namespace: &str) -> Result<Self> {
        if namespace.is_empty() {
            return Ok(Self {
                subject: "rp".into(),
                stream: "RP".into(),
                bucket: "rp".into(),
            });
        }
        let ok = namespace.len() <= 32
            && namespace
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !ok {
            return Err(DistError::Nats(format!(
                "the namespace {namespace:?} may have only a-z, 0-9 and _ (at most 32)"
            )));
        }
        Ok(Self {
            subject: format!("rp.{namespace}"),
            stream: format!("RP_{}", namespace.to_ascii_uppercase()),
            bucket: format!("rp_{namespace}"),
        })
    }

    fn stream(&self, what: &str) -> String {
        format!("{}_{what}", self.stream)
    }

    fn bucket(&self, what: &str) -> String {
        format!("{}_{what}", self.bucket)
    }

    fn subject(&self, what: &str) -> String {
        format!("{}.{what}", self.subject)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DistError {
    #[error("NATS: {0}")]
    Nats(String),
    #[error("a message could not be read: {0}")]
    Json(#[from] serde_json::Error),
    #[error("checkpoint: {0}")]
    Checkpoint(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// How often a worker asks again for an approval while no coordinator is up.
const NO_COORDINATOR_RETRY: Duration = Duration::from_secs(2);

fn nats(e: impl std::fmt::Display) -> DistError {
    DistError::Nats(e.to_string())
}

pub type Result<T> = std::result::Result<T, DistError>;

/// How to reach the NATS cluster.
#[derive(Clone, Default)]
pub struct ClusterConfig {
    /// `nats://host:4222` (or `tls://…`); several separated by commas.
    pub url: String,
    /// A `.creds` file (JWT and NKey seed).
    pub creds_file: Option<PathBuf>,
    /// An NKey seed, when there is no creds file.
    pub nkey_seed: Option<String>,
    /// The CA of the servers' certificates; TLS is then required.
    pub ca_file: Option<PathBuf>,
    /// A client certificate and key, for mutual TLS.
    pub client_cert: Option<(PathBuf, PathBuf)>,
    /// Shown in the server's connection list.
    pub name: String,
    /// Copies of each stream and bucket (1 on a single NATS server, 3 in a cluster).
    pub replicas: usize,
    /// Keeps this deployment apart from others on the same NATS (empty: none).
    pub namespace: String,
}

impl std::fmt::Debug for ClusterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterConfig")
            .field("url", &self.url)
            .field("creds_file", &self.creds_file)
            .field("nkey_seed", &self.nkey_seed.is_some())
            .field("ca_file", &self.ca_file)
            .field("client_cert", &self.client_cert)
            .field("name", &self.name)
            .field("replicas", &self.replicas)
            .field("namespace", &self.namespace)
            .finish()
    }
}

/// A job a worker took.
pub struct JobDelivery {
    pub job: Job,
    /// 1 the first time, more when it was given to a worker before.
    pub attempt: u64,
    msg: std::sync::Arc<jetstream::Message>,
}

impl JobDelivery {
    /// Says the worker is still on it (before [`ACK_WAIT`] runs out).
    pub async fn progress(&self) -> Result<()> {
        self.msg
            .ack_with(jetstream::AckKind::Progress)
            .await
            .map_err(nats)
    }

    /// A handle that can send progress from another task.
    #[must_use]
    pub fn progress_handle(&self) -> ProgressHandle {
        ProgressHandle(std::sync::Arc::clone(&self.msg))
    }

    /// The job is done; it leaves the queue.
    pub async fn ack(&self) -> Result<()> {
        self.msg.double_ack().await.map_err(nats)
    }

    /// Gives the job back, to be delivered again after `delay`.
    pub async fn retry_later(&self, delay: Duration) -> Result<()> {
        self.msg
            .ack_with(jetstream::AckKind::Nak(Some(delay)))
            .await
            .map_err(nats)
    }
}

/// Sends "in progress" for a job.
#[derive(Clone)]
pub struct ProgressHandle(std::sync::Arc<jetstream::Message>);

impl ProgressHandle {
    pub async fn progress(&self) -> Result<()> {
        self.0
            .ack_with(jetstream::AckKind::Progress)
            .await
            .map_err(nats)
    }
}

/// A message of a worker, read by the coordinator.
pub struct Incoming {
    pub task: TaskId,
    pub msg: WorkerMsg,
    raw: jetstream::Message,
}

impl Incoming {
    /// The message is handled (stored): it is not delivered again.
    pub async fn ack(&self) -> Result<()> {
        self.raw.ack().await.map_err(nats)
    }
}

/// An approval a worker waits for.
pub struct ApprovalCall {
    pub task: TaskId,
    pub request: ApprovalRequest,
    reply: Option<async_nats::Subject>,
}

/// The connection to the cluster and its streams and buckets.
#[derive(Clone)]
pub struct Cluster {
    client: async_nats::Client,
    js: jetstream::Context,
    jobs: consumer::PullConsumer,
    events: stream::Stream,
    control: kv::Store,
    leases: kv::Store,
    workers: kv::Store,
    checkpoints: jetstream::object_store::ObjectStore,
    names: Names,
}

impl std::fmt::Debug for Cluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cluster").finish_non_exhaustive()
    }
}

fn subject_task(subject: &str) -> Option<TaskId> {
    TaskId::from_str(subject.rsplit('.').next()?).ok()
}

fn control_name(s: ControlState) -> &'static str {
    match s {
        ControlState::Run => "run",
        ControlState::Pause => "pause",
        ControlState::Takeover => "takeover",
        ControlState::Cancel => "cancel",
    }
}

fn control_of(b: &[u8]) -> ControlState {
    match b {
        b"pause" => ControlState::Pause,
        b"cancel" => ControlState::Cancel,
        b"takeover" => ControlState::Takeover,
        _ => ControlState::Run,
    }
}

impl Cluster {
    /// Connects and creates the streams, consumers and buckets that are missing.
    pub async fn connect(config: &ClusterConfig) -> Result<Self> {
        let mut opts = async_nats::ConnectOptions::new()
            .name(if config.name.is_empty() {
                "rustpilot"
            } else {
                &config.name
            })
            .retry_on_initial_connect()
            .max_reconnects(None);
        if let Some(f) = &config.creds_file {
            opts = opts.credentials_file(f).await?;
        }
        if let Some(seed) = &config.nkey_seed {
            opts = opts.nkey(seed.clone());
        }
        if let Some(ca) = &config.ca_file {
            opts = opts.add_root_certificates(ca.clone()).require_tls(true);
        }
        if let Some((cert, key)) = &config.client_cert {
            opts = opts.add_client_certificate(cert.clone(), key.clone());
        }
        let client = tokio::time::timeout(Duration::from_secs(30), opts.connect(&config.url))
            .await
            .map_err(|_| DistError::Nats(format!("no NATS server answered at {}", config.url)))?
            .map_err(nats)?;
        let names = Names::new(&config.namespace)?;
        Self::setup(client, config.replicas.max(1), names).await
    }

    async fn setup(client: async_nats::Client, replicas: usize, names: Names) -> Result<Self> {
        let js = jetstream::new(client.clone());
        let jobs_stream = js
            .get_or_create_stream(stream::Config {
                name: names.stream("JOBS"),
                subjects: vec![names.subject("jobs")],
                retention: stream::RetentionPolicy::WorkQueue,
                storage: stream::StorageType::File,
                num_replicas: replicas,
                duplicate_window: Duration::from_secs(120),
                ..Default::default()
            })
            .await
            .map_err(nats)?;
        let jobs = jobs_stream
            .get_or_create_consumer(
                WORKERS_CONSUMER,
                consumer::pull::Config {
                    durable_name: Some(WORKERS_CONSUMER.into()),
                    ack_policy: consumer::AckPolicy::Explicit,
                    ack_wait: ACK_WAIT,
                    max_ack_pending: 100_000,
                    ..Default::default()
                },
            )
            .await
            .map_err(nats)?;
        let events = js
            .get_or_create_stream(stream::Config {
                name: names.stream("EVENTS"),
                subjects: vec![
                    names.subject("ev.*"),
                    names.subject("shot.*"),
                    names.subject("end.*"),
                ],
                retention: stream::RetentionPolicy::Limits,
                storage: stream::StorageType::File,
                num_replicas: replicas,
                max_age: Duration::from_secs(7 * 24 * 3600),
                allow_direct: true,
                ..Default::default()
            })
            .await
            .map_err(nats)?;
        let bucket = |what: &str, max_age: Duration| kv::Config {
            bucket: names.bucket(what),
            history: 1,
            max_age,
            storage: stream::StorageType::File,
            num_replicas: replicas,
            ..Default::default()
        };
        let control = js
            .create_or_update_key_value(bucket("control", Duration::from_secs(7 * 24 * 3600)))
            .await
            .map_err(nats)?;
        let leases = js
            .create_or_update_key_value(bucket("leases", LEASE_TTL))
            .await
            .map_err(nats)?;
        let workers = js
            .create_or_update_key_value(bucket("workers", WORKER_TTL))
            .await
            .map_err(nats)?;
        let checkpoints = match js.get_object_store(names.bucket("checkpoints")).await {
            Ok(s) => s,
            Err(_) => js
                .create_object_store(jetstream::object_store::Config {
                    bucket: names.bucket("checkpoints"),
                    storage: stream::StorageType::File,
                    num_replicas: replicas,
                    ..Default::default()
                })
                .await
                .map_err(nats)?,
        };
        Ok(Self {
            client,
            js,
            jobs,
            events,
            control,
            leases,
            workers,
            checkpoints,
            names,
        })
    }

    /// The largest message the servers take (1 MiB unless configured otherwise).
    #[must_use]
    pub fn max_payload(&self) -> usize {
        self.client.server_info().max_payload
    }

    /// Waits until everything sent so far reached the server.
    pub async fn flush(&self) -> Result<()> {
        self.client.flush().await.map_err(nats)
    }

    // ---- jobs ---------------------------------------------------------------------------

    /// Queues a job. The same task queued twice within two minutes is queued once.
    pub async fn submit(&self, job: &Job) -> Result<()> {
        let mut headers = HeaderMap::new();
        headers.insert("Nats-Msg-Id", job.task_id.to_string().as_str());
        let mut job = job.clone();
        if job.traceparent.is_none() {
            job.traceparent = trace_context::current();
        }
        let job = &job;
        self.js
            .publish_with_headers(
                self.names.subject("jobs"),
                headers,
                serde_json::to_vec(job)?.into(),
            )
            .await
            .map_err(nats)?
            .await
            .map_err(nats)?;
        Ok(())
    }

    /// The next job, waiting at most `wait`.
    pub async fn next_job(&self, wait: Duration) -> Result<Option<JobDelivery>> {
        let mut batch = self
            .jobs
            .fetch()
            .max_messages(1)
            .expires(wait)
            .messages()
            .await
            .map_err(nats)?;
        let Some(msg) = batch.next().await else {
            return Ok(None);
        };
        let msg = msg.map_err(nats)?;
        let attempt = msg
            .info()
            .map(|i| u64::try_from(i.delivered).unwrap_or(1))
            .unwrap_or(1);
        match serde_json::from_slice::<Job>(&msg.payload) {
            Ok(job) => Ok(Some(JobDelivery {
                job,
                attempt,
                msg: std::sync::Arc::new(msg),
            })),
            Err(e) => {
                tracing::error!("dropping a job that cannot be read: {e}");
                let _ = msg.ack_with(jetstream::AckKind::Term).await;
                Ok(None)
            }
        }
    }

    /// Jobs waiting for a worker, and jobs taken but not finished.
    pub async fn queue_depth(&self) -> Result<(u64, u64)> {
        let mut c = self.jobs.clone();
        let info = c.info().await.map_err(nats)?;
        Ok((
            info.num_pending,
            u64::try_from(info.num_ack_pending).unwrap_or(0),
        ))
    }

    // ---- worker messages ----------------------------------------------------------------

    /// Sends a message about a task and waits until the server has stored it.
    pub async fn publish(&self, task: TaskId, msg: &WorkerMsg) -> Result<()> {
        let subject = match msg {
            WorkerMsg::Events { .. } => self.names.subject(&format!("ev.{task}")),
            WorkerMsg::Screenshot { .. } => self.names.subject(&format!("shot.{task}")),
            WorkerMsg::Abandoned { .. } => self.names.subject(&format!("end.{task}")),
        };
        self.js
            .publish(subject, serde_json::to_vec(msg)?.into())
            .await
            .map_err(nats)?
            .await
            .map_err(nats)?;
        Ok(())
    }

    /// The last event message of a task, if any.
    async fn last_events(&self, task: TaskId) -> Result<Option<Vec<rp_core::EventEnvelope>>> {
        match self
            .events
            .get_last_raw_message_by_subject(&self.names.subject(&format!("ev.{task}")))
            .await
        {
            Ok(m) => match serde_json::from_slice::<WorkerMsg>(&m.payload)? {
                WorkerMsg::Events { events } => Ok(Some(events)),
                _ => Ok(None),
            },
            Err(e) if e.to_string().contains("no message found") => Ok(None),
            Err(e) => Err(nats(e)),
        }
    }

    /// The sequence number of the last event any worker sent for a task (0: none).
    pub async fn last_seq(&self, task: TaskId) -> Result<u64> {
        Ok(self
            .last_events(task)
            .await?
            .and_then(|e| e.last().map(|e| e.seq))
            .unwrap_or(0))
    }

    /// Whether a task has already ended (its last event is the end, or it was given up).
    pub async fn has_ended(&self, task: TaskId) -> Result<bool> {
        let finished = self.last_events(task).await?.is_some_and(|e| {
            e.last()
                .is_some_and(|e| matches!(e.event, TaskEvent::TaskFinished { .. }))
        });
        if finished {
            return Ok(true);
        }
        match self
            .events
            .get_last_raw_message_by_subject(&self.names.subject(&format!("end.{task}")))
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if e.to_string().contains("no message found") => Ok(false),
            Err(e) => Err(nats(e)),
        }
    }

    /// The workers' messages, oldest first, for the coordinator. Each must be acknowledged
    /// once handled; a coordinator that stopped gets the rest when it starts again.
    pub async fn worker_messages(&self) -> Result<impl Stream<Item = Result<Incoming>> + use<>> {
        let consumer: consumer::PullConsumer = self
            .events
            .get_or_create_consumer(
                COORDINATOR_CONSUMER,
                consumer::pull::Config {
                    durable_name: Some(COORDINATOR_CONSUMER.into()),
                    ack_policy: consumer::AckPolicy::Explicit,
                    ack_wait: Duration::from_secs(60),
                    max_ack_pending: 20_000,
                    ..Default::default()
                },
            )
            .await
            .map_err(nats)?;
        let messages = consumer.messages().await.map_err(nats)?;
        Ok(messages.filter_map(|m| async move {
            let raw = match m {
                Ok(raw) => raw,
                Err(e) => return Some(Err(nats(e))),
            };
            let Some(task) = subject_task(&raw.subject) else {
                let _ = raw.ack().await;
                return None;
            };
            match serde_json::from_slice::<WorkerMsg>(&raw.payload) {
                Ok(msg) => Some(Ok(Incoming { task, msg, raw })),
                Err(e) => {
                    tracing::error!(%task, "dropping a worker message that cannot be read: {e}");
                    let _ = raw.ack().await;
                    None
                }
            }
        }))
    }

    // ---- control ------------------------------------------------------------------------

    pub async fn set_control(&self, task: TaskId, state: ControlState) -> Result<()> {
        self.control
            .put(
                task.to_string(),
                Bytes::from_static(control_name(state).as_bytes()),
            )
            .await
            .map_err(nats)?;
        Ok(())
    }

    /// The state the user wants for a task (`Run` when never set).
    pub async fn control(&self, task: TaskId) -> Result<ControlState> {
        Ok(self
            .control
            .get(task.to_string())
            .await
            .map_err(nats)?
            .map_or(ControlState::Run, |b| control_of(&b)))
    }

    /// Every later change of a task's control state.
    pub async fn watch_control(
        &self,
        task: TaskId,
    ) -> Result<impl Stream<Item = ControlState> + use<>> {
        let watch = self.control.watch(task.to_string()).await.map_err(nats)?;
        Ok(watch.filter_map(|e| async move {
            let e = e.ok()?;
            (e.operation == kv::Operation::Put).then(|| control_of(&e.value))
        }))
    }

    pub async fn clear_control(&self, task: TaskId) -> Result<()> {
        self.control.purge(task.to_string()).await.map_err(nats)
    }

    // ---- leases -------------------------------------------------------------------------

    /// Takes the lease of a task for `worker`; `None` when another worker holds it.
    pub async fn take_lease(&self, task: TaskId, worker: &str) -> Result<Option<u64>> {
        match self
            .leases
            .create(task.to_string(), Bytes::copy_from_slice(worker.as_bytes()))
            .await
        {
            Ok(rev) => Ok(Some(rev)),
            Err(e) if e.kind() == kv::CreateErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(nats(e)),
        }
    }

    /// Renews a lease taken at `revision`; fails once another worker has it.
    pub async fn renew_lease(&self, task: TaskId, worker: &str, revision: u64) -> Result<u64> {
        self.leases
            .update(
                task.to_string(),
                Bytes::copy_from_slice(worker.as_bytes()),
                revision,
            )
            .await
            .map_err(nats)
    }

    pub async fn drop_lease(&self, task: TaskId) -> Result<()> {
        self.leases.purge(task.to_string()).await.map_err(nats)
    }

    /// The worker running a task, if any.
    pub async fn lease_holder(&self, task: TaskId) -> Result<Option<String>> {
        Ok(self
            .leases
            .get(task.to_string())
            .await
            .map_err(nats)?
            .map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    // ---- workers ------------------------------------------------------------------------

    pub async fn heartbeat(&self, info: &WorkerInfo) -> Result<()> {
        self.workers
            .put(&info.id, serde_json::to_vec(info)?.into())
            .await
            .map_err(nats)?;
        Ok(())
    }

    pub async fn forget_worker(&self, id: &str) -> Result<()> {
        self.workers.purge(id).await.map_err(nats)
    }

    /// The workers heard from within [`WORKER_TTL`].
    pub async fn workers(&self) -> Result<Vec<WorkerInfo>> {
        let mut keys = self.workers.keys().await.map_err(nats)?;
        let mut out = Vec::new();
        while let Some(k) = keys.next().await {
            let k = k.map_err(nats)?;
            if let Some(v) = self.workers.get(k).await.map_err(nats)?
                && let Ok(w) = serde_json::from_slice::<WorkerInfo>(&v)
            {
                out.push(w);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    // ---- approvals ----------------------------------------------------------------------

    /// Asks the coordinator (and so a user) to approve an action; waits at most `timeout`.
    pub async fn ask_approval(
        &self,
        task: TaskId,
        request: &ApprovalRequest,
        timeout: Duration,
    ) -> Result<ApprovalAnswer> {
        let body = Bytes::from(serde_json::to_vec(&ApprovalAsk::of(request))?);
        let subject = self.names.subject(&format!("approve.{task}"));
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let asked = self
                .client
                .send_request(
                    subject.clone(),
                    Request::new().payload(body.clone()).timeout(Some(left)),
                )
                .await;
            match asked {
                Ok(reply) => {
                    return Ok(serde_json::from_slice::<ApprovalReply>(&reply.payload)?.answer);
                }
                // No coordinator up (one restarting): ask again until the wait is over.
                Err(e)
                    if e.kind() == async_nats::RequestErrorKind::NoResponders
                        && left > NO_COORDINATOR_RETRY =>
                {
                    tokio::time::sleep(NO_COORDINATOR_RETRY).await;
                }
                Err(e) => return Err(nats(e)),
            }
        }
    }

    /// Approval requests of every worker. Several coordinators share them.
    pub async fn approval_calls(&self) -> Result<impl Stream<Item = ApprovalCall> + use<>> {
        let sub = self
            .client
            .queue_subscribe(self.names.subject("approve.*"), "coordinators".into())
            .await
            .map_err(nats)?;
        Ok(sub.filter_map(|m| async move {
            let task = subject_task(&m.subject)?;
            let ask: ApprovalAsk = serde_json::from_slice(&m.payload).ok()?;
            Some(ApprovalCall {
                task,
                request: ask.into_request(),
                reply: m.reply,
            })
        }))
    }

    /// Answers an approval request.
    pub async fn answer(&self, call: ApprovalCall, answer: ApprovalAnswer) -> Result<()> {
        if let Some(reply) = call.reply {
            self.client
                .publish(reply, serde_json::to_vec(&ApprovalReply { answer })?.into())
                .await
                .map_err(nats)?;
        }
        Ok(())
    }

    // ---- live view ----------------------------------------------------------------------

    pub async fn publish_frame(&self, task: TaskId, jpeg: Vec<u8>) -> Result<()> {
        self.client
            .publish(self.names.subject(&format!("frames.{task}")), jpeg.into())
            .await
            .map_err(nats)
    }

    /// Live-view pictures of every task.
    pub async fn frames(&self) -> Result<impl Stream<Item = (TaskId, Bytes)> + use<>> {
        let sub = self
            .client
            .subscribe(self.names.subject("frames.*"))
            .await
            .map_err(nats)?;
        Ok(sub.filter_map(|m| async move { Some((subject_task(&m.subject)?, m.payload)) }))
    }

    /// Deletes every stream and bucket of this deployment, with all they hold (uninstall,
    /// tests).
    pub async fn remove_everything(&self) -> Result<()> {
        let n = &self.names;
        for s in [n.stream("JOBS"), n.stream("EVENTS")] {
            self.js.delete_stream(&s).await.map_err(nats)?;
        }
        for b in [n.bucket("control"), n.bucket("leases"), n.bucket("workers")] {
            self.js.delete_key_value(&b).await.map_err(nats)?;
        }
        self.js
            .delete_object_store(n.bucket("checkpoints"))
            .await
            .map_err(nats)?;
        Ok(())
    }

    pub(crate) fn checkpoints(&self) -> &jetstream::object_store::ObjectStore {
        &self.checkpoints
    }
}

pub mod trace_context {
    //! The trace of a task across processes. The binaries install hooks (`rp-telemetry`)
    //! when tracing is on; without them nothing is carried.

    use std::sync::OnceLock;

    type Current = dyn Fn() -> Option<String> + Send + Sync;
    type Adopt = dyn Fn(&tracing::Span, &str) + Send + Sync;

    static HOOKS: OnceLock<(Box<Current>, Box<Adopt>)> = OnceLock::new();

    /// `current` gives the W3C `traceparent` of the current span; `adopt` makes a span a
    /// child of one.
    pub fn install(current: Box<Current>, adopt: Box<Adopt>) {
        let _ = HOOKS.set((current, adopt));
    }

    pub(crate) fn current() -> Option<String> {
        HOOKS.get().and_then(|(c, _)| c())
    }

    pub(crate) fn adopt(span: &tracing::Span, traceparent: &str) {
        if let Some((_, a)) = HOOKS.get() {
            a(span, traceparent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_name_their_task() {
        let id = TaskId::new();
        assert_eq!(subject_task(&format!("rp.ev.{id}")), Some(id));
        assert_eq!(subject_task("rp.ev.not-a-task"), None);
        for s in [
            ControlState::Run,
            ControlState::Pause,
            ControlState::Cancel,
            ControlState::Takeover,
        ] {
            assert_eq!(control_of(control_name(s).as_bytes()), s);
        }
    }

    #[test]
    fn a_namespace_renames_everything() {
        let plain = Names::new("").unwrap();
        assert_eq!(plain.stream("JOBS"), "RP_JOBS");
        assert_eq!(plain.bucket("leases"), "rp_leases");
        assert_eq!(plain.subject("ev.*"), "rp.ev.*");
        let ns = Names::new("t_1").unwrap();
        assert_eq!(ns.stream("JOBS"), "RP_T_1_JOBS");
        assert_eq!(ns.bucket("leases"), "rp_t_1_leases");
        assert_eq!(ns.subject("ev.*"), "rp.t_1.ev.*");
        assert!(Names::new("a.b").is_err());
        assert!(Names::new("A").is_err());
    }

    #[test]
    fn the_nkey_seed_is_not_in_debug() {
        let c = ClusterConfig {
            url: "nats://127.0.0.1:4222".into(),
            nkey_seed: Some("SUAMK2FG4MI6UE3ACF3FK3OIQBCEIEZV7NSWFFEW63UXMRLFM2XLAXK4GY".into()),
            ..ClusterConfig::default()
        };
        assert!(!format!("{c:?}").contains("SUAM"));
    }
}
