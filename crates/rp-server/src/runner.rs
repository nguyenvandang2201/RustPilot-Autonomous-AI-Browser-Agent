//! Runs the tasks: a queue with a fixed number of slots, one browser session per task.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rp_agent::{
    AcceptAll, AgentDeps, EventSink, Judge, LlmJudge, TaskControl, TraceWriter, run_task_with_id,
};
use rp_browser::{LiveView, SessionOptions, TakeoverHandle};
use rp_core::{EventEnvelope, FailureKind, Limits, TaskEvent, TaskId, TaskSpec, UserInput};
pub use rp_orchestrator::runtime::{
    BrowserSource, ChromeSource, ConfigLlm, LlmChoice, LlmSource, TaskBrowser,
};
use rp_orchestrator::supervisor::Supervisor;
use rp_orchestrator::{JobOutput, RobotsSource};
use rp_policy::{PolicyConfig, RulePolicy};
use rp_protocol::{CreateTask, Highlight, ServerMsg, TaskKind, TaskSummary, encode_frame};
use rp_store::Store;
use tokio::sync::Semaphore;

use crate::ServerConfig;
use crate::approvals::{Approvals, UiApprover};
use crate::error::ApiError;
use crate::hub::Hub;

/// Sends a run's events to the hub (and from there to the store and the UI).
pub(crate) struct HubSink(pub(crate) Arc<Hub>);

impl EventSink for HubSink {
    fn emit(&self, event: &EventEnvelope) {
        self.0.publish(event);
    }
}

/// Records what the agent saw that matters for security in the audit log.
pub(crate) struct AuditSink(pub(crate) Store);

impl EventSink for AuditSink {
    fn emit(&self, env: &EventEnvelope) {
        let (action, detail) = match &env.event {
            TaskEvent::InjectionSuspected { url, reason, .. } => {
                ("injection.suspected", format!("{url}: {reason}"))
            }
            TaskEvent::TaskFinished { status, .. } => ("task.finished", format!("{status:?}")),
            _ => return,
        };
        let store = self.0.clone();
        let task = env.task_id.to_string();
        let ts = env.ts_ms;
        tokio::spawn(async move {
            if let Err(e) = store.audit(ts, "agent", action, Some(&task), &detail).await {
                tracing::error!("audit log: {e}");
            }
        });
    }
}

/// Who drives a task's browser.
struct Takeover {
    handle: TakeoverHandle,
    /// The connection and the user holding it, while taken over.
    holder: Option<(u64, String)>,
}

pub(crate) struct Runner {
    pub store: Store,
    pub hub: Arc<Hub>,
    pub approvals: Arc<Approvals>,
    llm: Arc<dyn LlmSource>,
    browsers: Arc<dyn BrowserSource>,
    pub(crate) runs_dir: PathBuf,
    pub(crate) config: Arc<ServerConfig>,
    slots: Arc<Semaphore>,
    /// Tasks workers run (cluster mode).
    pub(crate) remote: Mutex<HashMap<TaskId, crate::cluster::Remote>>,
    /// Set when the server stops: the loops of cluster mode end.
    pub(crate) stopping: tokio::sync::watch::Sender<bool>,
    controls: Mutex<HashMap<TaskId, Arc<TaskControl>>>,
    takeovers: Mutex<HashMap<TaskId, Takeover>>,
    /// Research trees, started on first use.
    supervisor: OnceLock<Supervisor<JobOutput>>,
    robots: OnceLock<Option<Arc<dyn RobotsSource>>>,
    pub queued: AtomicUsize,
    pub running: AtomicUsize,
}

/// What kind of run a queued task gets.
struct Job {
    kind: TaskKind,
    researchers: usize,
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Prompts longer than this are refused.
const MAX_PROMPT_CHARS: usize = 20_000;

impl Runner {
    pub fn new(
        store: Store,
        hub: Arc<Hub>,
        approvals: Arc<Approvals>,
        llm: Arc<dyn LlmSource>,
        browsers: Arc<dyn BrowserSource>,
        runs_dir: PathBuf,
        config: Arc<ServerConfig>,
    ) -> Self {
        Self {
            store,
            hub,
            approvals,
            llm,
            browsers,
            runs_dir,
            slots: Arc::new(Semaphore::new(config.max_parallel.max(1))),
            config,
            controls: Mutex::new(HashMap::new()),
            remote: Mutex::new(HashMap::new()),
            stopping: tokio::sync::watch::Sender::new(false),
            takeovers: Mutex::new(HashMap::new()),
            supervisor: OnceLock::new(),
            robots: OnceLock::new(),
            queued: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
        }
    }

    fn controls(&self) -> std::sync::MutexGuard<'_, HashMap<TaskId, Arc<TaskControl>>> {
        self.controls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn control(&self, task: TaskId) -> Option<Arc<TaskControl>> {
        self.controls().get(&task).cloned()
    }

    pub(crate) fn insert_control(&self, task: TaskId, control: Arc<TaskControl>) {
        self.controls().insert(task, control);
    }

    fn takeovers(&self) -> std::sync::MutexGuard<'_, HashMap<TaskId, Takeover>> {
        self.takeovers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn audit(&self, actor: &str, action: &str, task: TaskId, detail: &str) {
        let task = task.to_string();
        if let Err(e) = self
            .store
            .audit(now_ms(), actor, action, Some(&task), detail)
            .await
        {
            tracing::error!("audit log: {e}");
        }
    }

    fn notice_takeover(&self, task: TaskId, active: bool, by: Option<String>) {
        let msg = ServerMsg::Takeover {
            task_id: task,
            active,
            by,
        };
        if let Some(ch) = self.hub.channel(task) {
            ch.notice(&msg);
        }
    }

    /// Hands a task's browser to the user on connection `conn`: the agent waits.
    pub async fn take_over(&self, task: TaskId, conn: u64, who: &str) -> Result<(), ApiError> {
        let control = self
            .control(task)
            .ok_or_else(|| ApiError::Conflict("the task is not running".into()))?;
        {
            let mut map = self.takeovers();
            let slot = map.get_mut(&task).ok_or_else(|| {
                ApiError::Conflict("the task has no browser that can be taken over yet".into())
            })?;
            match &slot.holder {
                Some((c, _)) if *c == conn => return Ok(()),
                Some((_, by)) => {
                    return Err(ApiError::Conflict(format!("{by} already has the browser")));
                }
                None => {}
            }
            if !control.take_over() {
                return Err(ApiError::Conflict(
                    "the task cannot be taken over now".into(),
                ));
            }
            slot.holder = Some((conn, who.to_owned()));
        }
        self.notice_takeover(task, true, Some(who.to_owned()));
        self.audit(who, "takeover.started", task, "").await;
        Ok(())
    }

    /// Gives the browser back to the agent. Only the holder may, unless `force`.
    pub async fn hand_back(&self, task: TaskId, conn: u64, force: bool) -> Result<(), ApiError> {
        let who = {
            let mut map = self.takeovers();
            let Some(slot) = map.get_mut(&task) else {
                return Err(ApiError::Conflict("the task is not taken over".into()));
            };
            match &slot.holder {
                Some((c, _)) if *c == conn || force => slot.holder.take().map(|(_, w)| w),
                Some((_, by)) => {
                    return Err(ApiError::Conflict(format!("{by} has the browser")));
                }
                None => return Err(ApiError::Conflict("the task is not taken over".into())),
            }
        };
        if let Some(c) = self.control(task) {
            c.hand_back();
        }
        self.notice_takeover(task, false, who.clone());
        self.audit(
            who.as_deref().unwrap_or("system"),
            "takeover.ended",
            task,
            "",
        )
        .await;
        Ok(())
    }

    /// Sends input from the holder of a takeover to the browser.
    pub async fn input(&self, task: TaskId, conn: u64, input: &UserInput) -> Result<(), ApiError> {
        if !input.is_valid() {
            return Err(ApiError::BadRequest("invalid input event".into()));
        }
        let handle = {
            let map = self.takeovers();
            match map.get(&task) {
                Some(Takeover {
                    handle,
                    holder: Some((c, _)),
                }) if *c == conn => handle.clone(),
                _ => {
                    return Err(ApiError::Conflict(
                        "take the browser over before sending input".into(),
                    ));
                }
            }
        };
        handle
            .send(input)
            .await
            .map_err(|e| ApiError::Conflict(format!("the browser did not take the input: {e}")))
    }

    /// A connection closed: whatever it held goes back to the agent.
    pub async fn release(&self, conn: u64) {
        let held: Vec<TaskId> = self
            .takeovers()
            .iter()
            .filter(|(_, t)| t.holder.as_ref().is_some_and(|(c, _)| *c == conn))
            .map(|(id, _)| *id)
            .collect();
        for task in held {
            let _ = self.hand_back(task, conn, false).await;
        }
    }

    /// Who holds a task's browser, if anyone.
    pub fn takeover_holder(&self, task: TaskId) -> Option<String> {
        self.takeovers()
            .get(&task)
            .and_then(|t| t.holder.as_ref().map(|(_, w)| w.clone()))
    }

    pub async fn shutdown(&self) {
        self.stopping.send_replace(true);
        if self.config.cluster.is_some() {
            // The workers go on; the next coordinator follows their tasks again.
            return;
        }
        let controls: Vec<_> = self.controls().values().cloned().collect();
        for c in controls {
            c.cancel();
        }
        if let Some(s) = self.supervisor.get() {
            s.shutdown().await;
        }
        self.browsers.shutdown().await;
    }

    /// Checks a request, stores the task and queues it.
    pub async fn submit(self: &Arc<Self>, req: CreateTask) -> Result<TaskSummary, ApiError> {
        let prompt = req.prompt.trim().to_owned();
        if prompt.is_empty() {
            return Err(ApiError::BadRequest("the prompt is empty".into()));
        }
        if prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err(ApiError::BadRequest(format!(
                "the prompt is longer than {MAX_PROMPT_CHARS} characters"
            )));
        }
        let allowed = &self.config.policy_profiles;
        let policy_profile = req
            .policy_profile
            .or_else(|| allowed.first().cloned())
            .unwrap_or_else(|| "default".into());
        // Only built-in profiles the server allows: a request must not make the server
        // read a file.
        if !allowed.contains(&policy_profile) {
            return Err(ApiError::BadRequest(format!(
                "unknown policy profile `{policy_profile}` ({})",
                allowed.join(", ")
            )));
        }
        let policy = PolicyConfig::load(&policy_profile)
            .map_err(|e| ApiError::BadRequest(format!("policy: {e}")))?;
        let kind = req.mode.unwrap_or_default();
        let researchers = match req.researchers {
            Some(n) if !(1..=8).contains(&n) => {
                return Err(ApiError::BadRequest(
                    "researchers must be between 1 and 8".into(),
                ));
            }
            Some(n) => n as usize,
            None => self.config.research.researchers,
        };
        if kind == TaskKind::Research && self.config.cluster.is_some() {
            return Err(ApiError::BadRequest(
                "research tasks need a single server for now: this one queues tasks for workers"
                    .into(),
            ));
        }
        if kind == TaskKind::Agent && req.researchers.is_some() {
            return Err(ApiError::BadRequest(
                "researchers is for research tasks only".into(),
            ));
        }
        let model_profile = req.model_profile.unwrap_or_else(|| "default".into());
        let choice = self
            .llm
            .choose(&model_profile)
            .map_err(|e| ApiError::BadRequest(format!("model profile `{model_profile}`: {e}")))?;
        let budget = &policy.budget;
        let limits = Limits {
            max_steps: req.max_steps.unwrap_or(budget.max_steps).clamp(1, 200),
            max_duration: Duration::from_secs(
                req.max_duration_secs
                    .unwrap_or(budget.max_duration_secs)
                    .clamp(10, 4 * 3600),
            ),
            max_cost_usd: req
                .max_cost_usd
                .unwrap_or(budget.max_cost_usd)
                .clamp(0.0, 100.0),
        };
        let start_url = req
            .start_url
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty());
        let spec = TaskSpec {
            prompt,
            start_url,
            limits,
            policy_profile,
            model_profile,
        };

        let id = TaskId::new();
        self.store
            .create_task_of(id, None, kind, &spec, now_ms())
            .await?;
        self.hub.open(id);
        let control = Arc::new(TaskControl::new());
        self.controls().insert(id, Arc::clone(&control));
        let summary = self
            .store
            .task(id)
            .await?
            .map(|(s, _, _)| s)
            .ok_or(ApiError::NotFound)?;
        self.hub.announce(&ServerMsg::Task {
            task: summary.clone(),
        });
        self.queued.fetch_add(1, Ordering::SeqCst);

        if let Some(cluster) = self.config.cluster.clone() {
            let me = Arc::clone(self);
            let span = tracing::info_span!("task.queue", task = %id);
            tokio::spawn(tracing::Instrument::instrument(
                async move {
                    me.run_remote(&cluster, id, spec, control, false).await;
                    me.finish_remote(id).await;
                },
                span,
            ));
            return Ok(summary);
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            // A panic in a run must not leave the task looking alive.
            let inner = tokio::spawn({
                let me = Arc::clone(&me);
                let control = Arc::clone(&control);
                let span = tracing::info_span!("task.run", task = %id);
                tracing::Instrument::instrument(
                    async move {
                        let job = Job { kind, researchers };
                        me.run(id, spec, choice, policy, control, job).await;
                    },
                    span,
                )
            });
            if let Err(e) = inner.await {
                tracing::error!(task = %id, "the run stopped abnormally: {e}");
                let failure = FailureKind::LlmError {
                    detail: format!("internal error: {e}"),
                };
                let _ = me.store.fail_task(id, &failure, now_ms()).await;
            }
            me.finish(id).await;
        });
        Ok(summary)
    }

    pub(crate) async fn finish(&self, id: TaskId) {
        if let Some(Takeover {
            holder: Some((_, who)),
            ..
        }) = self.takeovers().remove(&id)
        {
            self.notice_takeover(id, false, Some(who));
        }
        self.hub.close(id).await;
        self.approvals.clear(id);
        self.controls().remove(&id);
        if let Ok(Some((task, _, _))) = self.store.task(id).await {
            self.hub.metrics.finished(&task);
            self.hub.announce(&ServerMsg::Task { task });
        }
    }

    async fn run(
        self: Arc<Self>,
        id: TaskId,
        spec: TaskSpec,
        choice: LlmChoice,
        policy: PolicyConfig,
        control: Arc<TaskControl>,
        job: Job,
    ) {
        let permit = tokio::select! {
            p = Arc::clone(&self.slots).acquire_owned() => p.ok(),
            () = control.cancelled() => None,
        };
        self.queued.fetch_sub(1, Ordering::SeqCst);
        let Some(_permit) = permit else {
            let _ = self
                .store
                .fail_task(id, &FailureKind::Cancelled, now_ms())
                .await;
            return;
        };
        self.running.fetch_add(1, Ordering::SeqCst);
        match job.kind {
            TaskKind::Agent => self.run_in_slot(id, &spec, choice, policy, control).await,
            TaskKind::Research => {
                self.research_in_slot(id, &spec, choice, policy, control, job.researchers)
                    .await;
            }
        }
        self.running.fetch_sub(1, Ordering::SeqCst);
    }

    async fn run_in_slot(
        &self,
        id: TaskId,
        spec: &TaskSpec,
        choice: LlmChoice,
        policy: PolicyConfig,
        control: Arc<TaskControl>,
    ) {
        let fail = |detail: String| FailureKind::BrowserCrashed { detail };
        let trace = match TraceWriter::create(&self.runs_dir, id) {
            Ok(t) => Arc::new(t),
            Err(e) => {
                let failure = FailureKind::LlmError {
                    detail: format!("could not create the trace folder: {e}"),
                };
                let _ = self.store.fail_task(id, &failure, now_ms()).await;
                return;
            }
        };
        // The shorter of the server's wait and the policy profile's.
        let timeout = self
            .config
            .approval_timeout
            .min(Duration::from_secs(policy.approval.timeout_secs));
        let approver = Arc::new(UiApprover {
            task: id,
            approvals: Arc::clone(&self.approvals),
            hub: Arc::clone(&self.hub),
            store: self.store.clone(),
            control: Arc::clone(&control),
            timeout,
        });
        let mut features = choice.features.clone();
        if features.secrets.is_none() {
            features.secrets.clone_from(&self.config.secrets);
        }
        let opened = self
            .browsers
            .open(SessionOptions {
                policy: Arc::new(RulePolicy::new(policy)),
                approver,
                download_dir: trace.dir().join("downloads"),
                features,
            })
            .await;
        let mut browser = match opened {
            Ok(b) => b,
            Err(e) => {
                let _ = self
                    .store
                    .fail_task(
                        id,
                        &fail(format!("could not open a browser: {e}")),
                        now_ms(),
                    )
                    .await;
                return;
            }
        };
        if let Some(handle) = browser.takeover() {
            self.takeovers().insert(
                id,
                Takeover {
                    handle,
                    holder: None,
                },
            );
        }
        let forwarders = match browser.live_view().await {
            Some(view) => self.forward_live_view(id, view),
            None => Vec::new(),
        };

        let judge: Arc<dyn Judge> = match choice.judge {
            Some(settings) => Arc::new(LlmJudge {
                llm: Arc::clone(&choice.provider),
                settings,
            }),
            None => Arc::new(AcceptAll),
        };
        let deps = AgentDeps {
            llm: choice.provider,
            actor: choice.actor,
            judge,
            human: None,
            sinks: vec![
                trace.clone() as Arc<dyn EventSink>,
                Arc::new(HubSink(Arc::clone(&self.hub))),
                Arc::new(AuditSink(self.store.clone())),
            ],
            trace: Some(trace),
            control: Some(control),
            options: choice.options,
        };
        let result = run_task_with_id(id, spec, &mut *browser, &deps).await;
        tracing::info!(task = %id, status = ?result.status, steps = result.steps, "task finished");
        for f in forwarders {
            f.abort();
        }
        if let Some(ch) = self.hub.channel(id) {
            ch.marks.send_replace(None);
        }
        browser.close().await;
    }

    async fn research_in_slot(
        &self,
        id: TaskId,
        spec: &TaskSpec,
        choice: LlmChoice,
        policy: PolicyConfig,
        control: Arc<TaskControl>,
        researchers: usize,
    ) {
        let downloads = self.runs_dir.join(id.to_string()).join("downloads");
        let mut features = choice.features.clone();
        if features.secrets.is_none() {
            features.secrets.clone_from(&self.config.secrets);
        }
        let session = move || SessionOptions {
            policy: Arc::new(RulePolicy::new(policy.clone())),
            approver: Arc::new(crate::research::ReadOnly),
            download_dir: downloads.clone(),
            features: features.clone(),
        };
        let judge: Arc<dyn Judge> = match &choice.judge {
            Some(settings) => Arc::new(LlmJudge {
                llm: Arc::clone(&choice.provider),
                settings: settings.clone(),
            }),
            None => Arc::new(AcceptAll),
        };
        let mut options = choice.options;
        // Researchers keep findings, not site hints.
        options.learn_hints = false;
        let settings = &self.config.research;
        crate::research::run(crate::research::ResearchRun {
            id,
            spec,
            researchers,
            store: self.store.clone(),
            hub: Arc::clone(&self.hub),
            browsers: Arc::clone(&self.browsers),
            session: Arc::new(session),
            llm: choice.provider,
            actor: choice.actor,
            reviewer: choice.judge,
            judge,
            options,
            settings,
            supervisor: crate::research::supervisor(&self.supervisor),
            robots: crate::research::robots(&self.robots, settings),
            control,
        })
        .await;
    }

    /// Copies the live view into the task's channel.
    fn forward_live_view(&self, id: TaskId, view: LiveView) -> Vec<tokio::task::JoinHandle<()>> {
        let Some(ch) = self.hub.channel(id) else {
            return Vec::new();
        };
        let LiveView {
            mut frames,
            mut marks,
        } = view;
        let c = Arc::clone(&ch);
        let pictures = tokio::spawn(async move {
            while frames.changed().await.is_ok() {
                let frame = frames.borrow_and_update().clone();
                if let Some(f) = frame {
                    c.frames
                        .send_replace(Some(encode_frame(id, &f.jpeg).into()));
                }
            }
        });
        let boxes = tokio::spawn(async move {
            while marks.changed().await.is_ok() {
                let mark = *marks.borrow_and_update();
                ch.marks.send_replace(mark.map(|m| Highlight {
                    x: m.x,
                    y: m.y,
                    width: m.width,
                    height: m.height,
                    viewport_width: m.viewport_width,
                    viewport_height: m.viewport_height,
                }));
            }
        });
        vec![pictures, boxes]
    }
}
