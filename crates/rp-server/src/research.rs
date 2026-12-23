//! Research tasks on the server: a lead with no browser plans the question, researchers run
//! as sub-tasks (each stored, streamed and listed under the lead) and a cited report is
//! written at the end.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use rp_agent::{EventSink, Executor, Judge};
use rp_browser::{BatchReport, SessionOptions};
use rp_core::{
    ApprovalAnswer, ApprovalRequest, Approver, EventEnvelope, FailureKind, TaskEvent, TaskId,
    TaskSpec, TaskStatus, ToolCall,
};
use rp_llm::ModelSettings;
use rp_memory::SemanticStore;
use rp_orchestrator::budget::Allowance;
use rp_orchestrator::scheduler::{DomainLimiter, DomainLimits};
use rp_orchestrator::supervisor::{JobEnd, JobSpec, Supervisor, SupervisorConfig};
use rp_orchestrator::{
    BrowserLeaser, ChildEnd, ChildInfo, Crew, CrewObserver, HttpRobots, JobOutput, Politeness,
    ResearchConfig, ResearchOutcome, RobotsSource, run_research,
};
use rp_protocol::{FindingView, ReportFormat, ServerMsg, TaskKind};
use rp_research::Finding;
use rp_research::plan::PlanLimits;
use rp_store::Store;

use crate::hub::Hub;
use crate::runner::{AuditSink, BrowserSource, HubSink, TaskBrowser, now_ms};

/// How research tasks run on this server.
#[derive(Clone)]
pub struct ResearchSettings {
    /// A search page with `{q}` for the query; `None`: researchers start from the task's
    /// start URL or find their own way.
    pub search_url: Option<String>,
    /// Obey robots.txt (fetched over HTTP and cached for a day).
    pub obey_robots: bool,
    /// Findings of earlier research, recalled for related questions and added to.
    pub memory: Option<Arc<Mutex<SemanticStore>>>,
    /// Researchers that run at once when a request does not say (1–8).
    pub researchers: usize,
}

impl Default for ResearchSettings {
    fn default() -> Self {
        Self {
            search_url: Some("https://html.duckduckgo.com/html/?q={q}".into()),
            obey_robots: true,
            memory: None,
            researchers: 4,
        }
    }
}

impl std::fmt::Debug for ResearchSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResearchSettings")
            .field("search_url", &self.search_url)
            .field("obey_robots", &self.obey_robots)
            .field("memory", &self.memory.is_some())
            .field("researchers", &self.researchers)
            .finish()
    }
}

/// Research agents only read: every action that would need approval is refused.
pub(crate) struct ReadOnly;

#[async_trait]
impl Approver for ReadOnly {
    async fn approve(&self, _req: &ApprovalRequest) -> ApprovalAnswer {
        ApprovalAnswer {
            approved: false,
            note: Some("research tasks only read; this action is not allowed".into()),
            value: None,
        }
    }
}

/// A browser session that is closed (its context disposed) when it is dropped.
struct Closing(Option<Box<dyn TaskBrowser>>);

impl Drop for Closing {
    fn drop(&mut self) {
        if let Some(b) = self.0.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(b.close());
        }
    }
}

#[async_trait]
impl Executor for Closing {
    async fn run_batch(&mut self, calls: &[ToolCall]) -> BatchReport {
        match self.0.as_mut() {
            Some(b) => b.run_batch(calls).await,
            None => BatchReport::default(),
        }
    }
    async fn page(&self) -> Option<(String, String)> {
        self.0.as_ref()?.page().await
    }
    async fn screenshot(&self) -> Option<Vec<u8>> {
        self.0.as_ref()?.screenshot().await
    }
    async fn fingerprint(&self) -> Option<u64> {
        self.0.as_ref()?.fingerprint().await
    }
    async fn after_takeover(&mut self) {
        if let Some(b) = self.0.as_mut() {
            b.after_takeover().await;
        }
    }
    async fn visited(&self) -> Vec<String> {
        match self.0.as_ref() {
            Some(b) => b.visited().await,
            None => Vec::new(),
        }
    }
    async fn source_page(&self) -> Option<(String, String)> {
        self.0.as_ref()?.source_page().await
    }
}

/// Researchers' browsers from the server's browser source, all with the lead's options.
struct SourceLeaser {
    browsers: Arc<dyn BrowserSource>,
    options: Arc<dyn Fn() -> SessionOptions + Send + Sync>,
}

#[async_trait]
impl BrowserLeaser for SourceLeaser {
    async fn lease(&self) -> Result<Box<dyn Executor>, String> {
        let b = self.browsers.open((self.options)()).await?;
        Ok(Box::new(Closing(Some(b))))
    }
}

/// Stores sub-tasks under their parent and streams their events like any task's.
struct TreeObserver {
    store: Store,
    hub: Arc<Hub>,
}

impl TreeObserver {
    async fn announce(&self, id: TaskId) {
        if let Ok(Some((task, _, _))) = self.store.task(id).await {
            self.hub.announce(&ServerMsg::Task { task });
        }
    }
}

#[async_trait]
impl CrewObserver for TreeObserver {
    async fn child_started(&self, child: &ChildInfo, spec: &TaskSpec) -> Vec<Arc<dyn EventSink>> {
        let stored = self
            .store
            .create_task_of(
                child.id,
                Some(child.parent),
                TaskKind::Agent,
                spec,
                now_ms(),
            )
            .await;
        if let Err(e) = stored {
            tracing::error!(task = %child.id, "could not store a sub-task: {e}");
        }
        self.hub.open(child.id);
        self.announce(child.id).await;
        vec![
            Arc::new(HubSink(Arc::clone(&self.hub))),
            Arc::new(AuditSink(self.store.clone())),
        ]
    }

    async fn child_finished(&self, child: &ChildInfo, end: &ChildEnd) {
        self.hub.close(child.id).await;
        if end.result.is_none() {
            let failure = match end.error.as_deref() {
                Some("cancelled") => FailureKind::Cancelled,
                other => FailureKind::Interrupted {
                    detail: other.unwrap_or("it did not run").to_owned(),
                },
            };
            let _ = self.store.fail_task(child.id, &failure, now_ms()).await;
        }
        self.announce(child.id).await;
    }
}

/// The lead's own events (it has no agent loop to write them).
struct LeadLog {
    id: TaskId,
    seq: AtomicU64,
    hub: Arc<Hub>,
}

impl LeadLog {
    fn emit(&self, event: TaskEvent) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.hub.publish(&EventEnvelope {
            task_id: self.id,
            seq,
            ts_ms: now_ms(),
            event,
        });
    }

    fn note(&self, text: String) {
        self.emit(TaskEvent::Thought { step: 0, text });
    }
}

/// What a finding looks like in the API.
#[must_use]
pub(crate) fn finding_view(n: usize, f: &Finding) -> FindingView {
    FindingView {
        n: u32::try_from(n).unwrap_or(u32::MAX),
        claim: f.claim.clone(),
        evidence_quote: f.evidence_quote.clone(),
        source_url: f.source_url.clone(),
        source_title: f.source_title.clone(),
        retrieved_at: f.retrieved_at,
        confidence: f64::from(f.confidence),
        subquestion: f.subquestion.clone().unwrap_or_default(),
        agent: f.agent.clone().unwrap_or_default(),
    }
}

/// Everything a research run needs from the runner.
pub(crate) struct ResearchRun<'a> {
    pub id: TaskId,
    pub spec: &'a TaskSpec,
    pub researchers: usize,
    pub store: Store,
    pub hub: Arc<Hub>,
    pub browsers: Arc<dyn BrowserSource>,
    pub session: Arc<dyn Fn() -> SessionOptions + Send + Sync>,
    pub llm: Arc<dyn rp_llm::LlmProvider>,
    pub actor: ModelSettings,
    pub reviewer: Option<ModelSettings>,
    pub judge: Arc<dyn Judge>,
    pub options: rp_agent::AgentOptions,
    pub settings: &'a ResearchSettings,
    pub supervisor: &'a Supervisor<JobOutput>,
    pub robots: Option<Arc<dyn RobotsSource>>,
    pub control: Arc<rp_agent::TaskControl>,
}

/// One supervisor for every research tree of the server; lead tasks only enter it once the
/// runner gave them a slot, so it never makes them wait.
pub(crate) fn supervisor(cell: &OnceLock<Supervisor<JobOutput>>) -> &Supervisor<JobOutput> {
    cell.get_or_init(|| {
        Supervisor::new(SupervisorConfig {
            slots: 64,
            quotas: Default::default(),
        })
    })
}

/// The robots.txt source shared by research tasks, if they obey robots.txt.
pub(crate) fn robots(
    cell: &OnceLock<Option<Arc<dyn RobotsSource>>>,
    settings: &ResearchSettings,
) -> Option<Arc<dyn RobotsSource>> {
    if !settings.obey_robots {
        return None;
    }
    cell.get_or_init(|| match HttpRobots::new(&[]) {
        Ok(r) => Some(Arc::new(r) as Arc<dyn RobotsSource>),
        Err(e) => {
            tracing::error!("robots.txt client: {e}");
            None
        }
    })
    .clone()
}

/// Runs a research task to its end: its events, findings and report are stored.
pub(crate) async fn run(r: ResearchRun<'_>) {
    let log = LeadLog {
        id: r.id,
        seq: AtomicU64::new(0),
        hub: Arc::clone(&r.hub),
    };
    log.emit(TaskEvent::TaskStarted {
        spec: r.spec.clone(),
    });
    let researchers = r
        .researchers
        .clamp(1, rp_orchestrator::crew::HARD_MAX_FANOUT);
    let polite = Politeness {
        robots: r.robots.clone(),
        limiter: Arc::new(DomainLimiter::new(DomainLimits::default())),
    };
    let crew = Crew {
        supervisor: r.supervisor.clone(),
        browsers: Arc::new(SourceLeaser {
            browsers: Arc::clone(&r.browsers),
            options: Arc::clone(&r.session),
        }),
        llm: Arc::clone(&r.llm),
        actor: r.actor.clone(),
        judge: r.judge,
        options: r.options,
        polite: Some(Arc::new(polite)),
        observer: Some(Arc::new(TreeObserver {
            store: r.store.clone(),
            hub: Arc::clone(&r.hub),
        })),
        user: "server".into(),
        policy_profile: r.spec.policy_profile.clone(),
        model_profile: r.spec.model_profile.clone(),
        max_fanout: researchers,
        child_cap: Allowance {
            cost_usd: f64::MAX,
            steps: 40,
        },
        child_max_duration: r.spec.limits.max_duration,
    };

    let store = r.store.clone();
    let hub = Arc::clone(&r.hub);
    let lead = r.id;
    let on_finding: rp_research::blackboard::OnFinding = Arc::new(move |n, f| {
        let view = finding_view(n, f);
        if let Some(ch) = hub.channel(lead) {
            ch.notice(&ServerMsg::Finding {
                task_id: lead,
                finding: view.clone(),
            });
        }
        let store = store.clone();
        tokio::spawn(async move {
            if let Err(e) = store.add_finding(lead, &view).await {
                tracing::error!(task = %lead, "could not store a finding: {e}");
            }
        });
    });
    let cfg = ResearchConfig {
        question: r.spec.prompt.clone(),
        limits: PlanLimits {
            max_subquestions: researchers,
            ..PlanLimits::default()
        },
        planner: Some(r.actor.clone()),
        writer: Some(r.actor.clone()),
        reviewer: r.reviewer,
        extractor: Some(r.actor),
        search_url: r.settings.search_url.clone(),
        budget: Allowance {
            cost_usd: r.spec.limits.max_cost_usd,
            steps: r.spec.limits.max_steps,
        },
        memory: r.settings.memory.clone(),
        on_finding: Some(on_finding),
    };
    log.note(format!(
        "Research with up to {researchers} researchers, in a budget of {} steps and ${:.2}.",
        r.spec.limits.max_steps, r.spec.limits.max_cost_usd
    ));

    let crew2 = crew.clone();
    let submitted = crew.supervisor.submit(
        JobSpec {
            id: r.id,
            ..JobSpec::root(&crew.user, "research")
        },
        move |ctx| async move {
            JobOutput::Research(Box::new(
                run_research(&crew2, ctx.id, ctx.control, cfg).await,
            ))
        },
    );
    let handle = match submitted {
        Ok(h) => h,
        Err(e) => {
            finish(
                &log,
                TaskStatus::Failed {
                    reason: FailureKind::LlmError {
                        detail: format!("the research could not start: {e}"),
                    },
                },
                None,
                0,
                0.0,
            );
            return;
        }
    };
    let tree = Arc::clone(&handle.control);
    let deadline = r.spec.limits.max_duration;
    let mut timed_out = false;
    let wait = handle.wait();
    tokio::pin!(wait);
    let end = tokio::select! {
        e = &mut wait => e,
        () = r.control.cancelled() => {
            tree.cancel();
            wait.await
        }
        () = tokio::time::sleep(deadline) => {
            timed_out = true;
            tree.cancel();
            wait.await
        }
    };
    let out = match end {
        JobEnd::Finished(JobOutput::Research(out)) => *out,
        JobEnd::Finished(JobOutput::Agent(_)) | JobEnd::Cancelled => {
            finish(
                &log,
                TaskStatus::Failed {
                    reason: FailureKind::Cancelled,
                },
                None,
                0,
                0.0,
            );
            return;
        }
        JobEnd::Panicked(why) => {
            finish(
                &log,
                TaskStatus::Failed {
                    reason: FailureKind::LlmError {
                        detail: format!("internal error: {why}"),
                    },
                },
                None,
                0,
                0.0,
            );
            return;
        }
    };
    report(&log, &r.store, &out, timed_out).await;
}

/// Stores the report and ends the lead.
async fn report(log: &LeadLog, store: &Store, out: &ResearchOutcome, timed_out: bool) {
    let u = &out.lead_usage;
    log.emit(TaskEvent::LlmUsage {
        step: 0,
        input: u.input_tokens,
        cache_read: u.cache_read_tokens,
        cache_write: u.cache_write_tokens,
        output: u.output_tokens,
        cost_usd: u.cost_usd,
    });
    let ok = out.researchers.iter().filter(|c| c.succeeded()).count();
    log.note(format!(
        "{} findings from {ok} of {} researchers; {} claims from {} sources.",
        out.findings.len(),
        out.researchers.len(),
        out.report.claims.len(),
        out.report.sources.len()
    ));
    if !out.citations.ok() {
        log.note(format!(
            "Citation check: {} sentences without a citation, {} sources not visited.",
            out.citations.uncited,
            out.citations.not_visited.len()
        ));
    }
    for (format, text) in [
        (
            ReportFormat::Md,
            rp_research::citations::to_markdown(&out.report),
        ),
        (
            ReportFormat::Json,
            serde_json::to_string_pretty(&rp_research::citations::to_json(&out.report))
                .unwrap_or_default(),
        ),
        (
            ReportFormat::Csv,
            rp_research::citations::to_csv(&out.report),
        ),
    ] {
        if let Err(e) = store.put_report(log.id, format, &text).await {
            tracing::error!(task = %log.id, "could not store the report: {e}");
        }
    }
    let steps: u32 = out
        .researchers
        .iter()
        .filter_map(|c| c.result.as_ref().map(|r| r.steps))
        .sum();
    let status = if out.cancelled && timed_out {
        TaskStatus::Failed {
            reason: FailureKind::TimeBudgetExceeded,
        }
    } else if out.cancelled {
        TaskStatus::Failed {
            reason: FailureKind::Cancelled,
        }
    } else if out.report.claims.is_empty() {
        TaskStatus::Failed {
            reason: FailureKind::JudgeRejected {
                feedback: "no finding could be checked against a page that was read".into(),
            },
        }
    } else {
        TaskStatus::Succeeded
    };
    let answer = rp_research::citations::to_markdown(&out.report);
    finish(log, status, Some(answer), steps, out.cost_usd());
}

fn finish(log: &LeadLog, status: TaskStatus, answer: Option<String>, steps: u32, cost: f64) {
    log.emit(TaskEvent::TaskFinished {
        status,
        answer,
        steps,
        cost_usd: cost,
    });
}
