//! The coordinator of cluster mode: the server queues tasks on NATS instead of running them,
//! and workers (`rp-worker`) run them. Their events, screenshots, approvals and live view come
//! back here, are stored and go to the UI as in single-server mode.
//!
//! The server holds no state a restart loses: the tasks it had queued or running are
//! queued again (a copy of a job that is still queued or running is dropped by the workers),
//! and what the workers sent meanwhile waits in the event stream.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use rp_agent::{ControlState, EventSink as _, TaskControl};
use rp_core::{ApprovalAnswer, FailureKind, TaskEvent, TaskId, TaskSpec};
use rp_orchestrator::dist::{Cluster, Job, WorkerMsg, safe_screenshot_name};
use rp_protocol::{TaskKind, encode_frame};

use crate::approvals::UiApprover;
use crate::runner::{AuditSink, Runner, now_ms};

/// What the coordinator knows of a task a worker runs.
pub(crate) struct Remote {
    /// A worker has sent its first events.
    pub started: bool,
    /// Told when the task has ended.
    pub done: Option<tokio::sync::oneshot::Sender<()>>,
    pub approval_timeout: Duration,
}

/// Worker messages stored per transaction at most.
const MESSAGE_BATCH: usize = 256;

impl Runner {
    /// Queues a task for the workers and follows it until it ends. `started`: a worker has
    /// already begun it (a task found running at start-up).
    pub(crate) async fn run_remote(
        self: &Arc<Self>,
        cluster: &Cluster,
        id: TaskId,
        spec: TaskSpec,
        control: Arc<TaskControl>,
        started: bool,
    ) {
        let (tx, mut done) = tokio::sync::oneshot::channel();
        let approval_timeout = rp_policy::PolicyConfig::load(&spec.policy_profile).map_or(
            self.config.approval_timeout,
            |p| {
                self.config
                    .approval_timeout
                    .min(Duration::from_secs(p.approval.timeout_secs))
            },
        );
        self.remote().insert(
            id,
            Remote {
                started,
                done: Some(tx),
                approval_timeout,
            },
        );
        if started {
            self.running
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let job = Job {
            task_id: id,
            spec,
            submitted_ms: now_ms(),
            traceparent: None,
        };
        let mut queued = false;
        for attempt in 1..=5u64 {
            match cluster.submit(&job).await {
                Ok(()) => {
                    queued = true;
                    break;
                }
                Err(e) => {
                    tracing::warn!(task = %id, "queuing the task (try {attempt}): {e}");
                    tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
                }
            }
        }
        if !queued {
            let failure = FailureKind::Interrupted {
                detail: "the task queue (NATS) could not be reached".into(),
            };
            let _ = self.store.fail_task(id, &failure, now_ms()).await;
            self.forget_remote(id);
            return;
        }

        // The state the user wants goes to the worker through the control bucket.
        let mut states = control.subscribe();
        // A change made before this point counts too (a task cancelled at once).
        states.mark_changed();
        let mut stopping = self.stopping.subscribe();
        let mut finished = true;
        loop {
            tokio::select! {
                _ = &mut done => break,
                // The server stops: the next one follows the task.
                () = async { let _ = stopping.wait_for(|s| *s).await; } => return,
                changed = states.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let state = *states.borrow_and_update();
                    if let Err(e) = cluster.set_control(id, state).await {
                        tracing::warn!(task = %id, "sending {state:?} to the worker: {e}");
                    }
                    if state == ControlState::Cancel && !self.remote_started(id) {
                        // No worker has begun it: it ends here, and a worker that takes the
                        // job sees it has ended.
                        let _ = self.store.fail_task(id, &FailureKind::Cancelled, now_ms()).await;
                        let ended = WorkerMsg::Abandoned { detail: "cancelled before it started".into() };
                        if let Err(e) = cluster.publish(id, &ended).await {
                            tracing::warn!(task = %id, "marking the job ended: {e}");
                        }
                        finished = false;
                        break;
                    }
                }
            }
        }
        self.forget_remote(id);
        if finished {
            let _ = cluster.clear_control(id).await;
        }
    }

    fn remote(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<TaskId, Remote>> {
        self.remote
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn remote_started(&self, id: TaskId) -> bool {
        self.remote().get(&id).is_some_and(|r| r.started)
    }

    fn forget_remote(&self, id: TaskId) {
        use std::sync::atomic::Ordering;
        if let Some(r) = self.remote().remove(&id) {
            if r.started {
                self.running.fetch_sub(1, Ordering::SeqCst);
            } else {
                self.queued.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    fn mark_started(&self, id: TaskId) {
        use std::sync::atomic::Ordering;
        let mut map = self.remote();
        if let Some(r) = map.get_mut(&id)
            && !r.started
        {
            r.started = true;
            self.queued.fetch_sub(1, Ordering::SeqCst);
            self.running.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn mark_ended(&self, id: TaskId) {
        if let Some(tx) = self.remote().get_mut(&id).and_then(|r| r.done.take()) {
            let _ = tx.send(());
        }
    }

    /// Follows again the tasks a previous coordinator had queued or running.
    pub(crate) async fn reattach(
        self: &Arc<Self>,
        cluster: &Cluster,
    ) -> Result<usize, rp_store::StoreError> {
        let ids = self.store.unfinished().await?;
        let mut n = 0;
        for id in ids {
            let Some((summary, spec, last_seq)) = self.store.task(id).await? else {
                continue;
            };
            if summary.kind == TaskKind::Research {
                let failure = FailureKind::Interrupted {
                    detail: "research tasks cannot go on after the server stopped".into(),
                };
                self.store.fail_task(id, &failure, now_ms()).await?;
                continue;
            }
            if last_seq > 0 {
                // Its events and checkpoint are gone from NATS (lost, or older than the
                // events stream keeps): going on would number new events over stored ones.
                match cluster.last_seq(id).await {
                    Ok(kept) if kept < last_seq => {
                        let detail = format!(
                            "the cluster no longer has this task's state (NATS keeps {kept} of \
                             its {last_seq} events)"
                        );
                        tracing::warn!(task = %id, "{detail}: ending it");
                        let ended = WorkerMsg::Abandoned {
                            detail: detail.clone(),
                        };
                        if let Err(e) = cluster.publish(id, &ended).await {
                            tracing::warn!(task = %id, "marking the job ended: {e}");
                        }
                        let failure = FailureKind::Interrupted { detail };
                        self.store.fail_task(id, &failure, now_ms()).await?;
                        continue;
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(task = %id, "reading its events from NATS: {e}"),
                }
            }
            self.hub.open(id);
            let control = Arc::new(TaskControl::new());
            match cluster.control(id).await {
                Ok(ControlState::Pause) => {
                    control.pause();
                }
                Ok(ControlState::Cancel) => control.cancel(),
                _ => {}
            }
            self.insert_control(id, Arc::clone(&control));
            let started = last_seq > 0;
            if !started {
                self.queued
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let me = Arc::clone(self);
            let cluster = cluster.clone();
            tokio::spawn(async move {
                me.run_remote(&cluster, id, spec, control, started).await;
                me.finish_remote(id).await;
            });
            n += 1;
        }
        Ok(n)
    }

    /// After a task a worker ran: the coordinator's copy of its screenshots goes.
    pub(crate) async fn finish_remote(&self, id: TaskId) {
        self.finish(id).await;
        let dir = self.runs_dir.join(id.to_string());
        if let Err(e) = tokio::fs::remove_dir_all(&dir).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("removing {}: {e}", dir.display());
        }
    }
}

/// Starts the loops that take in what the workers send; they end when the server stops.
pub(crate) fn start(runner: &Arc<Runner>, cluster: &Cluster) {
    fn until_stopped(
        runner: &Arc<Runner>,
        work: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let mut stopping = runner.stopping.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                () = work => {}
                () = async { let _ = stopping.wait_for(|s| *s).await; } => {}
            }
        });
    }
    until_stopped(runner, take_messages(Arc::clone(runner), cluster.clone()));
    until_stopped(runner, take_approvals(Arc::clone(runner), cluster.clone()));
    until_stopped(runner, take_frames(Arc::clone(runner), cluster.clone()));
}

/// Stores the workers' events and screenshots. A message is acknowledged once stored, so a
/// coordinator that stops gets the rest when it starts again.
async fn take_messages(runner: Arc<Runner>, cluster: Cluster) {
    let audit = AuditSink(runner.store.clone());
    loop {
        let stream = match cluster.worker_messages().await {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("reading the workers' messages: {e}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let mut chunks = std::pin::pin!(stream.ready_chunks(MESSAGE_BATCH));
        while let Some(chunk) = chunks.next().await {
            let mut handled = Vec::with_capacity(chunk.len());
            let mut ended = Vec::new();
            for item in chunk {
                let incoming = match item {
                    Ok(i) => i,
                    Err(e) => {
                        tracing::warn!("a worker message: {e}");
                        continue;
                    }
                };
                let task = incoming.task;
                match &incoming.msg {
                    WorkerMsg::Events { events } => {
                        runner.mark_started(task);
                        // A message delivered again repeats events already shown.
                        let shown = runner.hub.channel(task).map_or(0, |c| c.last_seq());
                        for env in events.iter().filter(|e| e.task_id == task && e.seq > shown) {
                            runner.hub.publish(env);
                            audit.emit(env);
                            if matches!(env.event, TaskEvent::TaskFinished { .. }) {
                                ended.push(task);
                            }
                        }
                    }
                    WorkerMsg::Screenshot { name, jpeg, .. } => {
                        if safe_screenshot_name(name) {
                            let dir = runner.runs_dir.join(task.to_string()).join("screenshots");
                            let written = match tokio::fs::create_dir_all(&dir).await {
                                Ok(()) => tokio::fs::write(dir.join(name), jpeg).await,
                                Err(e) => Err(e),
                            };
                            if let Err(e) = written {
                                tracing::warn!(%task, "keeping a screenshot: {e}");
                            }
                        }
                    }
                    WorkerMsg::Abandoned { detail } => {
                        tracing::warn!(%task, "a worker gave the task up: {detail}");
                        let failure = FailureKind::Interrupted {
                            detail: detail.clone(),
                        };
                        if let Err(e) = runner.store.fail_task(task, &failure, now_ms()).await {
                            tracing::error!(%task, "ending the task: {e}");
                        }
                        ended.push(task);
                    }
                }
                handled.push(incoming);
            }
            runner.hub.flush().await;
            for m in handled {
                if let Err(e) = m.ack().await {
                    tracing::warn!("acknowledging a worker message: {e}");
                }
            }
            for task in ended {
                runner.mark_ended(task);
            }
        }
        tracing::warn!("the workers' message stream ended; reading it again");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Shows the workers' approval requests to the users and sends back the answers.
async fn take_approvals(runner: Arc<Runner>, cluster: Cluster) {
    loop {
        let calls = match cluster.approval_calls().await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("listening for approvals: {e}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let mut calls = std::pin::pin!(calls);
        while let Some(call) = calls.next().await {
            let runner = Arc::clone(&runner);
            let cluster = cluster.clone();
            tokio::spawn(async move {
                let task = call.task;
                let Some(control) = runner.control(task) else {
                    // Not a task this server follows (it ended): nobody can approve.
                    let _ = cluster.answer(call, ApprovalAnswer::no()).await;
                    return;
                };
                let timeout = runner
                    .remote()
                    .get(&task)
                    .map_or(runner.config.approval_timeout, |r| r.approval_timeout);
                let approver = UiApprover {
                    task,
                    approvals: Arc::clone(&runner.approvals),
                    hub: Arc::clone(&runner.hub),
                    store: runner.store.clone(),
                    control,
                    timeout,
                };
                let answer = rp_core::Approver::approve(&approver, &call.request).await;
                if let Err(e) = cluster.answer(call, answer).await {
                    tracing::warn!(%task, "sending the approval to the worker: {e}");
                }
            });
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Copies the workers' live view into the tasks' channels.
async fn take_frames(runner: Arc<Runner>, cluster: Cluster) {
    loop {
        let frames = match cluster.frames().await {
            Ok(f) => f,
            Err(e) => {
                tracing::error!("listening for the live view: {e}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let mut frames = std::pin::pin!(frames);
        while let Some((task, jpeg)) = frames.next().await {
            if let Some(ch) = runner.hub.channel(task) {
                ch.frames
                    .send_replace(Some(encode_frame(task, &jpeg).into()));
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Lines of `/metrics` about the cluster.
pub(crate) async fn metrics(cluster: &Cluster) -> String {
    let mut out = String::new();
    if let Ok((pending, taken)) = cluster.queue_depth().await {
        out.push_str(&format!(
            "# HELP rustpilot_queue_pending Tasks waiting for a worker.\n# TYPE rustpilot_queue_pending gauge\nrustpilot_queue_pending {pending}\n\
             # HELP rustpilot_queue_taken Tasks a worker has taken and not finished.\n# TYPE rustpilot_queue_taken gauge\nrustpilot_queue_taken {taken}\n"
        ));
    }
    if let Ok(workers) = cluster.workers().await {
        let slots: usize = workers.iter().map(|w| w.slots).sum();
        let busy: usize = workers.iter().map(|w| w.running.len()).sum();
        let draining = workers.iter().filter(|w| w.draining).count();
        out.push_str(&format!(
            "# HELP rustpilot_workers Workers heard from recently.\n# TYPE rustpilot_workers gauge\nrustpilot_workers {}\n\
             # HELP rustpilot_workers_draining Workers stopping.\n# TYPE rustpilot_workers_draining gauge\nrustpilot_workers_draining {draining}\n\
             # HELP rustpilot_worker_slots Tasks the workers can run at once.\n# TYPE rustpilot_worker_slots gauge\nrustpilot_worker_slots {slots}\n\
             # HELP rustpilot_worker_slots_busy Slots running a task.\n# TYPE rustpilot_worker_slots_busy gauge\nrustpilot_worker_slots_busy {busy}\n",
            workers.len()
        ));
    }
    out
}
