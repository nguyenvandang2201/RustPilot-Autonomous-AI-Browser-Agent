//! Runs the tasks: a queue with a fixed number of slots, one browser session per task.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rp_agent::setup::Toggles;
use rp_agent::{
    AcceptAll, AgentDeps, AgentOptions, EventSink, Executor, Judge, LlmJudge, TaskControl,
    TraceWriter, run_task_with_id,
};
use rp_browser::{Browser, ChromeConfig, LiveView, Session, SessionFeatures, SessionOptions};
use rp_core::{EventEnvelope, FailureKind, Limits, TaskId, TaskSpec};
use rp_llm::{LlmConfig, LlmProvider, ModelSettings, ProviderKind};
use rp_memory::HintStore;
use rp_policy::{PolicyConfig, RulePolicy};
use rp_protocol::{CreateTask, Highlight, ServerMsg, TaskSummary, encode_frame};
use rp_store::Store;
use tokio::sync::Semaphore;

use crate::approvals::{Approvals, UiApprover};
use crate::error::ApiError;
use crate::hub::Hub;

/// The model of a run.
pub struct LlmChoice {
    pub provider: Arc<dyn LlmProvider>,
    pub actor: ModelSettings,
    /// `None`: the final answer is accepted without a judge.
    pub judge: Option<ModelSettings>,
    /// Browser features for the task's session (vision, Set-of-Mark, semantic `find`).
    pub features: SessionFeatures,
    /// Planner, memory and context management for the agent.
    pub options: AgentOptions,
}

/// Picks the model for a task by profile name.
pub trait LlmSource: Send + Sync {
    /// `profile` is `default` or a profile of the LLM configuration.
    fn choose(&self, profile: &str) -> Result<LlmChoice, String>;
}

/// Models from `config/llm.toml`.
pub struct ConfigLlm {
    pub config: LlmConfig,
    pub use_judge: bool,
    /// Site hints shared by every task.
    pub memory: Option<Arc<HintStore>>,
}

impl LlmSource for ConfigLlm {
    fn choose(&self, profile: &str) -> Result<LlmChoice, String> {
        let name = (profile != "default").then_some(profile);
        let (_, p) = self.config.profile(name).map_err(|e| e.to_string())?;
        let provider = self.config.provider(p).map_err(|e| e.to_string())?;
        let toggles = Toggles::standard(p.vision, p.provider == ProviderKind::Anthropic);
        let (features, options) =
            rp_agent::setup::standard(&provider, &p.actor, toggles, self.memory.clone());
        Ok(LlmChoice {
            provider,
            actor: p.actor.clone(),
            judge: self.use_judge.then(|| p.judge.clone()),
            features,
            options,
        })
    }
}

/// A browser session as the server uses it.
#[async_trait]
pub trait TaskBrowser: Executor {
    /// A viewer of the live view, if the browser has one.
    async fn live_view(&mut self) -> Option<LiveView>;
    async fn close(self: Box<Self>);
}

#[async_trait]
impl TaskBrowser for Session {
    async fn live_view(&mut self) -> Option<LiveView> {
        Some(Session::live_view(self).await)
    }

    async fn close(self: Box<Self>) {
        Session::close(*self).await;
    }
}

/// Where task sessions come from.
#[async_trait]
pub trait BrowserSource: Send + Sync {
    async fn open(&self, opts: SessionOptions) -> Result<Box<dyn TaskBrowser>, String>;
    /// Stops what it started (the server is stopping).
    async fn shutdown(&self) {}
}

/// One Chrome shared by every task, each in its own browser context. Chrome is started on
/// first use and again if it died.
pub struct ChromeSource {
    config: ChromeConfig,
    browser: tokio::sync::Mutex<Option<Browser>>,
}

impl ChromeSource {
    #[must_use]
    pub fn new(config: ChromeConfig) -> Self {
        Self {
            config,
            browser: tokio::sync::Mutex::new(None),
        }
    }
}

#[async_trait]
impl BrowserSource for ChromeSource {
    async fn open(&self, opts: SessionOptions) -> Result<Box<dyn TaskBrowser>, String> {
        let mut slot = self.browser.lock().await;
        let alive = match slot.as_ref() {
            Some(b) => b.is_alive().await,
            None => false,
        };
        if !alive {
            if let Some(dead) = slot.take() {
                dead.shutdown().await;
            }
            *slot = Some(
                Browser::launch(&self.config)
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
        let browser = slot.as_ref().ok_or("Chrome is not running")?;
        let session = browser.new_session(opts).await.map_err(|e| e.to_string())?;
        Ok(Box::new(session))
    }

    async fn shutdown(&self) {
        if let Some(b) = self.browser.lock().await.take() {
            b.shutdown().await;
        }
    }
}

/// Sends a run's events to the hub (and from there to the store and the UI).
struct HubSink(Arc<Hub>);

impl EventSink for HubSink {
    fn emit(&self, event: &EventEnvelope) {
        self.0.publish(event);
    }
}

pub(crate) struct Runner {
    pub store: Store,
    pub hub: Arc<Hub>,
    pub approvals: Arc<Approvals>,
    llm: Arc<dyn LlmSource>,
    browsers: Arc<dyn BrowserSource>,
    runs_dir: PathBuf,
    slots: Arc<Semaphore>,
    controls: Mutex<HashMap<TaskId, Arc<TaskControl>>>,
    approval_timeout: Duration,
    pub queued: AtomicUsize,
    pub running: AtomicUsize,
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
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Store,
        hub: Arc<Hub>,
        approvals: Arc<Approvals>,
        llm: Arc<dyn LlmSource>,
        browsers: Arc<dyn BrowserSource>,
        runs_dir: PathBuf,
        max_parallel: usize,
        approval_timeout: Duration,
    ) -> Self {
        Self {
            store,
            hub,
            approvals,
            llm,
            browsers,
            runs_dir,
            slots: Arc::new(Semaphore::new(max_parallel.max(1))),
            controls: Mutex::new(HashMap::new()),
            approval_timeout,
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

    pub async fn shutdown(&self) {
        let controls: Vec<_> = self.controls().values().cloned().collect();
        for c in controls {
            c.cancel();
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
        let policy_profile = req.policy_profile.unwrap_or_else(|| "default".into());
        // Only the built-in profiles: a request must not make the server read a file.
        if !matches!(policy_profile.as_str(), "default" | "test") {
            return Err(ApiError::BadRequest(format!(
                "unknown policy profile `{policy_profile}` (default, test)"
            )));
        }
        let policy = PolicyConfig::load(&policy_profile)
            .map_err(|e| ApiError::BadRequest(format!("policy: {e}")))?;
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
        self.store.create_task(id, &spec, now_ms()).await?;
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

        let me = Arc::clone(self);
        tokio::spawn(async move {
            // A panic in a run must not leave the task looking alive.
            let inner = tokio::spawn({
                let me = Arc::clone(&me);
                let control = Arc::clone(&control);
                async move { me.run(id, spec, choice, policy, control).await }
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

    async fn finish(&self, id: TaskId) {
        self.hub.close(id).await;
        self.approvals.clear(id);
        self.controls().remove(&id);
        if let Ok(Some((task, _, _))) = self.store.task(id).await {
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
        self.run_in_slot(id, &spec, choice, policy, control).await;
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
        let approver = Arc::new(UiApprover {
            task: id,
            approvals: Arc::clone(&self.approvals),
            hub: Arc::clone(&self.hub),
            control: Arc::clone(&control),
            timeout: self.approval_timeout,
        });
        let opened = self
            .browsers
            .open(SessionOptions {
                policy: Arc::new(RulePolicy::new(policy)),
                approver,
                download_dir: trace.dir().join("downloads"),
                features: choice.features.clone(),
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
