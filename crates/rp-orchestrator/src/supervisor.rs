//! The supervisor: runs tasks and their sub-tasks in one process.
//!
//! - Root tasks wait in a priority queue for one of a fixed number of slots, and each user
//!   has a quota of running root tasks.
//! - Sub-tasks start at once, without a slot: a parent waiting for its children while
//!   holding a slot would otherwise deadlock once every slot held a waiting parent. Their
//!   number is bounded by the fan-out of their parent and by the budget of the tree.
//! - Every task gets a [`TaskControl`]; a sub-task's control is a child of its parent's, so
//!   cancelling a task cancels everything under it.
//!
//! One driver task owns the `JoinSet`, so a task that panics is still accounted for.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rp_agent::{ControlState, TaskControl};
use rp_core::TaskId;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::dag::{NodeState, TaskTree};
use crate::queue::{MemoryQueue, Priority, Queued, TaskQueue};
use crate::quota::Quotas;

/// Waits remembered for the scheduling-latency figures.
const WAIT_SAMPLES: usize = 1024;

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Root tasks running at once.
    pub slots: usize,
    pub quotas: Quotas,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            slots: 2,
            quotas: Quotas::default(),
        }
    }
}

/// What to run.
#[derive(Debug, Clone)]
pub struct JobSpec {
    pub id: TaskId,
    /// `Some` for a sub-task: it starts at once and is cancelled with its parent.
    pub parent: Option<TaskId>,
    pub user: String,
    pub priority: Priority,
    pub label: String,
}

impl JobSpec {
    #[must_use]
    pub fn root(user: &str, label: &str) -> Self {
        Self {
            id: TaskId::new(),
            parent: None,
            user: user.to_owned(),
            priority: 0,
            label: label.to_owned(),
        }
    }

    #[must_use]
    pub fn child_of(parent: TaskId, user: &str, label: &str) -> Self {
        Self {
            parent: Some(parent),
            ..Self::root(user, label)
        }
    }
}

/// What a running task is given.
#[derive(Debug, Clone)]
pub struct JobContext {
    pub id: TaskId,
    pub parent: Option<TaskId>,
    /// 0 for a root task.
    pub depth: u32,
    pub control: Arc<TaskControl>,
    /// From submission to start.
    pub waited: Duration,
}

/// How a task ended.
#[derive(Debug)]
pub enum JobEnd<T> {
    Finished(T),
    /// Cancelled before it started.
    Cancelled,
    Panicked(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubmitError {
    #[error("the supervisor is shutting down")]
    Closed,
    #[error("{0}")]
    Tree(String),
    #[error("a task {0} already exists")]
    Duplicate(TaskId),
}

pub type Work<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Make<T> = Box<dyn FnOnce(JobContext) -> Work<T> + Send>;

struct Waiting<T> {
    spec: JobSpec,
    make: Make<T>,
    done: oneshot::Sender<JobEnd<T>>,
    queued_at: Instant,
    control: Arc<TaskControl>,
    depth: u32,
}

impl<T> Queued for Waiting<T> {
    fn priority(&self) -> Priority {
        self.spec.priority
    }
    fn user(&self) -> &str {
        &self.spec.user
    }
}

struct Running<T> {
    id: TaskId,
    user: String,
    root: bool,
    control: Arc<TaskControl>,
    done: oneshot::Sender<JobEnd<T>>,
}

struct State<T> {
    queue: MemoryQueue<Waiting<T>>,
    /// Sub-tasks waiting for the driver to start them.
    ready: Vec<Waiting<T>>,
    running_roots: usize,
    running_children: usize,
    per_user: HashMap<String, usize>,
    tree: TaskTree,
    controls: HashMap<TaskId, Arc<TaskControl>>,
    waits: VecDeque<Duration>,
}

struct Shared<T> {
    config: SupervisorConfig,
    state: Mutex<State<T>>,
    wake: Notify,
    closed: AtomicBool,
    idle: Notify,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        match self.state.lock() {
            Ok(s) => s,
            Err(p) => p.into_inner(),
        }
    }
}

/// Counters for tests, the UI and leak checks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SupervisorStats {
    pub queued: usize,
    pub running_roots: usize,
    pub running_children: usize,
    /// Tasks of trees that have not finished yet.
    pub tree_nodes: usize,
    /// Scheduling latency (submission to start, while a slot was free) over recent tasks.
    pub wait_p50: Duration,
    pub wait_p95: Duration,
}

/// A handle on a submitted task.
pub struct JobHandle<T> {
    pub id: TaskId,
    pub control: Arc<TaskControl>,
    rx: oneshot::Receiver<JobEnd<T>>,
}

impl<T> JobHandle<T> {
    /// Waits for the task to end.
    pub async fn wait(self) -> JobEnd<T> {
        self.rx
            .await
            .unwrap_or_else(|_| JobEnd::Panicked("the supervisor stopped".into()))
    }

    pub fn cancel(&self) {
        self.control.cancel();
    }
}

/// Cheap to clone; every clone drives the same tasks.
pub struct Supervisor<T: Send + 'static> {
    shared: Arc<Shared<T>>,
}

impl<T: Send + 'static> Clone for Supervisor<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T: Send + 'static> Supervisor<T> {
    /// Starts the driver on the current Tokio runtime.
    #[must_use]
    pub fn new(config: SupervisorConfig) -> Self {
        let shared = Arc::new(Shared {
            config,
            state: Mutex::new(State {
                queue: MemoryQueue::default(),
                ready: Vec::new(),
                running_roots: 0,
                running_children: 0,
                per_user: HashMap::new(),
                tree: TaskTree::default(),
                controls: HashMap::new(),
                waits: VecDeque::new(),
            }),
            wake: Notify::new(),
            closed: AtomicBool::new(false),
            idle: Notify::new(),
        });
        tokio::spawn(drive(Arc::clone(&shared)));
        Self { shared }
    }

    /// Queues a task (a root) or starts it (a sub-task).
    pub fn submit<F, Fut>(&self, spec: JobSpec, make: F) -> Result<JobHandle<T>, SubmitError>
    where
        F: FnOnce(JobContext) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(SubmitError::Closed);
        }
        let (done, rx) = oneshot::channel();
        let control;
        {
            let mut s = self.shared.lock();
            if s.controls.contains_key(&spec.id) {
                return Err(SubmitError::Duplicate(spec.id));
            }
            control = match spec.parent {
                Some(p) => s
                    .controls
                    .get(&p)
                    .map(TaskControl::child)
                    .ok_or_else(|| SubmitError::Tree(format!("no running task {p}")))?,
                None => Arc::new(TaskControl::new()),
            };
            let depth = s
                .tree
                .add(spec.id, spec.parent, &spec.label)
                .map_err(SubmitError::Tree)?;
            s.controls.insert(spec.id, Arc::clone(&control));
            let waiting = Waiting {
                make: Box::new(move |ctx| Box::pin(make(ctx)) as Work<T>),
                done,
                queued_at: Instant::now(),
                control: Arc::clone(&control),
                depth,
                spec: spec.clone(),
            };
            if spec.parent.is_some() {
                s.ready.push(waiting);
            } else {
                s.queue.push(waiting);
            }
        }
        self.shared.wake.notify_one();
        Ok(JobHandle {
            id: spec.id,
            control,
            rx,
        })
    }

    /// Cancels a task and everything under it. Returns whether the task was known.
    pub fn cancel(&self, id: TaskId) -> bool {
        let control = self.shared.lock().controls.get(&id).cloned();
        match control {
            Some(c) => {
                c.cancel();
                self.shared.wake.notify_one();
                true
            }
            None => false,
        }
    }

    /// The control of a queued or running task.
    #[must_use]
    pub fn control(&self, id: TaskId) -> Option<Arc<TaskControl>> {
        self.shared.lock().controls.get(&id).cloned()
    }

    /// The sub-tasks of a task (and theirs), parents first, the task itself excluded.
    #[must_use]
    pub fn descendants(&self, id: TaskId) -> Vec<TaskId> {
        let s = self.shared.lock();
        let mut all = s.tree.descendants_and_self(id);
        all.remove(0);
        all.retain(|d| s.tree.get(*d).is_some());
        all
    }

    #[must_use]
    pub fn stats(&self) -> SupervisorStats {
        let s = self.shared.lock();
        let mut waits: Vec<Duration> = s.waits.iter().copied().collect();
        waits.sort();
        let at = |q: f64| {
            if waits.is_empty() {
                Duration::ZERO
            } else {
                let i = ((waits.len() as f64 * q).ceil() as usize).clamp(1, waits.len()) - 1;
                waits[i]
            }
        };
        SupervisorStats {
            queued: s.queue.len() + s.ready.len(),
            running_roots: s.running_roots,
            running_children: s.running_children,
            tree_nodes: s.tree.len(),
            wait_p50: at(0.50),
            wait_p95: at(0.95),
        }
    }

    /// Cancels everything and waits until every task has ended.
    pub async fn shutdown(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let controls: Vec<_> = self.shared.lock().controls.values().cloned().collect();
        for c in controls {
            c.cancel();
        }
        loop {
            let idle = self.shared.idle.notified();
            self.shared.wake.notify_one();
            {
                let s = self.shared.lock();
                if s.controls.is_empty() {
                    return;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), idle).await;
        }
    }
}

impl<T: Send + 'static> Drop for Supervisor<T> {
    fn drop(&mut self) {
        // The driver holds the other reference; wake it so it can stop.
        if Arc::strong_count(&self.shared) == 2 {
            self.shared.wake.notify_one();
        }
    }
}

/// The driver: starts what may start and accounts for what ended.
async fn drive<T: Send + 'static>(shared: Arc<Shared<T>>) {
    let mut set: JoinSet<T> = JoinSet::new();
    let mut running: HashMap<tokio::task::Id, Running<T>> = HashMap::new();
    loop {
        // Start what may start.
        let mut starts = Vec::new();
        let mut cancelled = Vec::new();
        {
            let mut s = shared.lock();
            // Queued roots whose control was cancelled never start.
            while let Some(w) = s
                .queue
                .remove(&|w: &Waiting<T>| w.control.state() == ControlState::Cancel)
            {
                cancelled.push(w);
            }
            for w in std::mem::take(&mut s.ready) {
                if w.control.state() == ControlState::Cancel {
                    cancelled.push(w);
                } else {
                    s.running_children += 1;
                    starts.push(w);
                }
            }
            let mut counts = s.per_user.clone();
            while s.running_roots < shared.config.slots.max(1) {
                let may = |user: &str| {
                    shared
                        .config
                        .quotas
                        .allows(user, counts.get(user).copied().unwrap_or(0))
                };
                let Some(w) = s.queue.pop_eligible(&may) else {
                    break;
                };
                *counts.entry(w.spec.user.clone()).or_insert(0) += 1;
                s.running_roots += 1;
                *s.per_user.entry(w.spec.user.clone()).or_insert(0) += 1;
                starts.push(w);
            }
            for w in &cancelled {
                s.controls.remove(&w.spec.id);
                s.tree.set_state(w.spec.id, NodeState::Cancelled);
            }
            for w in &starts {
                s.tree.set_state(w.spec.id, NodeState::Running);
                let waited = w.queued_at.elapsed();
                if s.waits.len() >= WAIT_SAMPLES {
                    s.waits.pop_front();
                }
                s.waits.push_back(waited);
            }
        }
        for w in cancelled {
            let _ = w.done.send(JobEnd::Cancelled);
        }
        for w in starts {
            let ctx = JobContext {
                id: w.spec.id,
                parent: w.spec.parent,
                depth: w.depth,
                control: Arc::clone(&w.control),
                waited: w.queued_at.elapsed(),
            };
            let handle = set.spawn((w.make)(ctx));
            running.insert(
                handle.id(),
                Running {
                    id: w.spec.id,
                    user: w.spec.user,
                    root: w.spec.parent.is_none(),
                    control: w.control,
                    done: w.done,
                },
            );
        }

        let idle = {
            let s = shared.lock();
            running.is_empty() && s.controls.is_empty()
        };
        if idle {
            shared.idle.notify_waiters();
        }

        tokio::select! {
            () = shared.wake.notified() => {}
            Some(joined) = set.join_next_with_id(), if !set.is_empty() => {
                let (id, end) = match joined {
                    Ok((id, out)) => (id, JobEnd::Finished(out)),
                    Err(e) => {
                        let why = if e.is_panic() { "the task panicked" } else { "the task was aborted" };
                        (e.id(), JobEnd::Panicked(why.into()))
                    }
                };
                if let Some(r) = running.remove(&id) {
                    {
                        let mut s = shared.lock();
                        if r.root {
                            s.running_roots = s.running_roots.saturating_sub(1);
                            if let Some(n) = s.per_user.get_mut(&r.user) {
                                *n = n.saturating_sub(1);
                                if *n == 0 {
                                    s.per_user.remove(&r.user);
                                }
                            }
                        } else {
                            s.running_children = s.running_children.saturating_sub(1);
                        }
                        let state = match (&end, r.control.state()) {
                            (JobEnd::Panicked(_), _) => NodeState::Failed,
                            (_, ControlState::Cancel) => NodeState::Cancelled,
                            _ => NodeState::Done,
                        };
                        s.controls.remove(&r.id);
                        s.tree.set_state(r.id, state);
                    }
                    let _ = r.done.send(end);
                }
            }
        }
        // Every handle on the supervisor is gone and nothing runs: stop.
        if Arc::strong_count(&shared) == 1 && set.is_empty() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn sup(slots: usize) -> Supervisor<u32> {
        Supervisor::new(SupervisorConfig {
            slots,
            quotas: Quotas::default(),
        })
    }

    #[tokio::test]
    async fn roots_wait_for_a_slot_and_run_by_priority() {
        let s = sup(1);
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(Notify::new());
        let running = Arc::new(Notify::new());
        let first = {
            let gate = Arc::clone(&gate);
            let running = Arc::clone(&running);
            s.submit(JobSpec::root("u", "first"), move |_| async move {
                running.notify_one();
                gate.notified().await;
                0
            })
            .unwrap()
        };
        // The slot is taken before the others arrive.
        running.notified().await;
        let mut handles = Vec::new();
        for (name, p) in [("low", 0), ("high", 9), ("mid", 5)] {
            let order = Arc::clone(&order);
            let mut spec = JobSpec::root("u", name);
            spec.priority = p;
            handles.push(
                s.submit(spec, move |_| async move {
                    order.lock().unwrap().push(name);
                    1
                })
                .unwrap(),
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(s.stats().queued, 3);
        gate.notify_one();
        assert!(matches!(first.wait().await, JobEnd::Finished(0)));
        for h in handles {
            h.wait().await;
        }
        assert_eq!(*order.lock().unwrap(), ["high", "mid", "low"]);
    }

    #[tokio::test]
    async fn one_user_cannot_take_every_slot() {
        let s = Supervisor::<u32>::new(SupervisorConfig {
            slots: 2,
            quotas: Quotas {
                default: Some(1),
                ..Quotas::default()
            },
        });
        let gate = Arc::new(Notify::new());
        let started = Arc::new(Mutex::new(Vec::new()));
        let mut handles = Vec::new();
        for (user, name) in [("an", "an1"), ("an", "an2"), ("binh", "binh1")] {
            let gate = Arc::clone(&gate);
            let started = Arc::clone(&started);
            handles.push(
                s.submit(JobSpec::root(user, name), move |_| async move {
                    started.lock().unwrap().push(name);
                    gate.notified().await;
                    0
                })
                .unwrap(),
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut now = started.lock().unwrap().clone();
        now.sort_unstable();
        assert_eq!(
            now,
            ["an1", "binh1"],
            "an2 waits for an's quota, not for a slot"
        );
        gate.notify_waiters();
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.notify_waiters();
        for h in handles {
            h.wait().await;
        }
    }

    #[tokio::test]
    async fn sub_tasks_do_not_wait_for_slots_so_parents_cannot_deadlock() {
        let s = sup(1);
        let s2 = s.clone();
        let parent = s
            .submit(JobSpec::root("u", "lead"), move |ctx| async move {
                let mut kids = Vec::new();
                for i in 0..4 {
                    kids.push(
                        s2.submit(JobSpec::child_of(ctx.id, "u", "kid"), move |c| async move {
                            assert_eq!(c.depth, 1);
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            i
                        })
                        .unwrap(),
                    );
                }
                let mut sum = 0;
                for k in kids {
                    if let JobEnd::Finished(v) = k.wait().await {
                        sum += v;
                    }
                }
                sum
            })
            .unwrap();
        let end = tokio::time::timeout(Duration::from_secs(5), parent.wait())
            .await
            .unwrap();
        assert!(matches!(end, JobEnd::Finished(6)));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(s.stats().tree_nodes, 0, "finished trees are forgotten");
    }

    #[tokio::test]
    async fn cancelling_a_parent_stops_every_sub_task() {
        let s = sup(2);
        let s2 = s.clone();
        let stopped = Arc::new(AtomicUsize::new(0));
        let stopped2 = Arc::clone(&stopped);
        let parent = s
            .submit(JobSpec::root("u", "lead"), move |ctx| async move {
                let mut kids = Vec::new();
                for _ in 0..3 {
                    let stopped = Arc::clone(&stopped2);
                    let s3 = s2.clone();
                    kids.push(
                        s2.submit(JobSpec::child_of(ctx.id, "u", "kid"), move |c| async move {
                            // A grandchild too.
                            let g = s3
                                .submit(JobSpec::child_of(c.id, "u", "grandkid"), |g| async move {
                                    g.control.cancelled().await;
                                    2
                                })
                                .unwrap();
                            c.control.cancelled().await;
                            g.wait().await;
                            stopped.fetch_add(1, Ordering::SeqCst);
                            1
                        })
                        .unwrap(),
                    );
                }
                ctx.control.cancelled().await;
                for k in kids {
                    k.wait().await;
                }
                0
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(s.descendants(parent.id).len(), 6);
        let t = Instant::now();
        assert!(s.cancel(parent.id));
        tokio::time::timeout(Duration::from_secs(5), parent.wait())
            .await
            .unwrap();
        assert_eq!(stopped.load(Ordering::SeqCst), 3);
        assert!(t.elapsed() < Duration::from_secs(1));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let st = s.stats();
        assert_eq!(
            (st.running_roots, st.running_children, st.tree_nodes),
            (0, 0, 0)
        );
    }

    #[tokio::test]
    async fn queued_tasks_can_be_cancelled_and_panics_are_reported() {
        let s = sup(1);
        let gate = Arc::new(Notify::new());
        let g = Arc::clone(&gate);
        let busy = s
            .submit(JobSpec::root("u", "busy"), move |_| async move {
                g.notified().await;
                0
            })
            .unwrap();
        let waiting = s
            .submit(JobSpec::root("u", "waiting"), |_| async { 1 })
            .unwrap();
        waiting.cancel();
        assert!(matches!(waiting.wait().await, JobEnd::Cancelled));
        gate.notify_one();
        busy.wait().await;
        #[allow(clippy::panic)]
        let boom = s
            .submit(JobSpec::root("u", "boom"), |_| async { panic!("boom") })
            .unwrap();
        assert!(matches!(boom.wait().await, JobEnd::Panicked(_)));
        let after = s
            .submit(JobSpec::root("u", "after"), |_| async { 7 })
            .unwrap();
        assert!(matches!(after.wait().await, JobEnd::Finished(7)));
        assert_eq!(
            s.stats().running_roots,
            0,
            "the panicked task gave its slot back"
        );
    }

    #[tokio::test]
    async fn starting_a_task_with_a_free_slot_takes_well_under_10_ms() {
        let s = sup(4);
        for _ in 0..200 {
            let h = s
                .submit(JobSpec::root("u", "quick"), |_| async { 0 })
                .unwrap();
            h.wait().await;
        }
        let st = s.stats();
        println!(
            "scheduling latency: p50 {:?}, p95 {:?}",
            st.wait_p50, st.wait_p95
        );
        assert!(st.wait_p95 < Duration::from_millis(10), "{:?}", st.wait_p95);
    }

    #[tokio::test]
    async fn shutdown_cancels_and_waits() {
        let s = sup(2);
        let h = s
            .submit(JobSpec::root("u", "long"), |c| async move {
                c.control.cancelled().await;
                5
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        tokio::time::timeout(Duration::from_secs(5), s.shutdown())
            .await
            .unwrap();
        assert!(matches!(h.wait().await, JobEnd::Finished(5)));
        assert_eq!(
            s.submit(JobSpec::root("u", "late"), |_| async { 0 }).err(),
            Some(SubmitError::Closed)
        );
    }
}
