//! Running many agents in one process: the supervisor and its queue, per-user quotas,
//! politeness per domain, budgets shared by a tree of tasks, and the tree itself.
//!
//! On top of these: sub-agents ([`crew`], the `spawn_subagent` tool in [`subagent`]), the
//! research pipeline ([`research`]) and robots.txt with per-domain rate limits on every
//! navigation ([`polite`]).
//!
//! Cluster mode ([`dist`]): workers on other machines take tasks from NATS JetStream and
//! resume a task from its checkpoint when its worker dies. [`runtime`] holds what the server
//! and the workers share to run a task.

pub mod budget;
pub mod crew;
pub mod dag;
pub mod dist;
pub mod polite;
pub mod queue;
pub mod quota;
pub mod research;
pub mod runtime;
pub mod scheduler;
pub mod subagent;
pub mod supervisor;

pub use budget::{Allowance, Budget, BudgetError, DEFAULT_MAX_DEPTH, Reservation};
pub use crew::{
    BrowserLeaser, ChildEnd, ChildInfo, ChildTask, Crew, CrewObserver, JobOutput, PoolLeaser,
};
pub use dag::{NodeState, TaskTree, TreeNode};
pub use polite::{HttpRobots, PoliteExecutor, Politeness, RobotsSource, StaticRobots};
pub use queue::{MemoryQueue, Priority, Queued, TaskQueue};
pub use quota::Quotas;
pub use research::{ResearchConfig, ResearchOutcome, run_research, submit_research};
pub use scheduler::{DomainLimiter, DomainLimits, DomainPermit};
pub use subagent::SpawnSubagent;
pub use supervisor::{
    JobContext, JobEnd, JobHandle, JobSpec, SubmitError, Supervisor, SupervisorConfig,
    SupervisorStats,
};
