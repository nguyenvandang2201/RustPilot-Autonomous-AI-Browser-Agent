use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;

use rp_core::{EventEnvelope, TaskEvent, TaskId, TaskSpec};
use rp_protocol::{
    FindingView, ReportFormat, StepView, TaskKind, TaskList, TaskState, TaskSummary, apply_event,
};
use sha2::{Digest as _, Sha256};
use sqlx::any::{AnyArguments, AnyPoolOptions, AnyRow};
use sqlx::migrate::Migrator;
use sqlx::{Any, AnyPool, AssertSqlSafe, Executor as _, Row as _};

use crate::blobs::{Blobs, LocalBlobs};

static SQLITE_MIGRATIONS: Migrator = sqlx::migrate!("./migrations/sqlite");
static POSTGRES_MIGRATIONS: Migrator = sqlx::migrate!("./migrations/postgres");

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Db(#[from] sqlx::Error),
    #[error("migration: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("stored JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("files: {0}")]
    Io(#[from] std::io::Error),
    #[error("no task {0}")]
    NoTask(TaskId),
    #[error("unsupported database URL (want sqlite:… or postgres://…)")]
    Url,
    #[error("{0}")]
    Unsupported(&'static str),
}

pub(crate) type Result<T> = std::result::Result<T, StoreError>;

/// A stored file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub id: String,
    pub task_id: Option<String>,
    pub kind: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
    /// Where the bytes are in the store's [`Blobs`]; read them with [`Store::read_artifact`].
    pub key: String,
}

/// The database a [`Store`] runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// One node: a file, WAL mode.
    Sqlite,
    /// Several nodes share it.
    Postgres,
}

impl Backend {
    /// The SQL text for this database: `?` placeholders become `$1`, `$2`, … on PostgreSQL.
    pub(crate) fn sql(self, sql: &str) -> String {
        match self {
            Self::Sqlite => sql.to_owned(),
            Self::Postgres => {
                let mut out = String::with_capacity(sql.len() + 8);
                let (mut n, mut quoted) = (0, false);
                for c in sql.chars() {
                    match c {
                        '\'' => {
                            quoted = !quoted;
                            out.push(c);
                        }
                        '?' if !quoted => {
                            n += 1;
                            out.push('$');
                            out.push_str(&n.to_string());
                        }
                        _ => out.push(c),
                    }
                }
                out
            }
        }
    }

    /// The larger of two values.
    fn greatest(self) -> &'static str {
        match self {
            Self::Sqlite => "MAX",
            Self::Postgres => "GREATEST",
        }
    }

    /// `f(haystack, needle)`: the 1-based position of `needle`, 0 when absent.
    fn position(self) -> &'static str {
        match self {
            Self::Sqlite => "instr",
            Self::Postgres => "strpos",
        }
    }

    fn migrator(self) -> &'static Migrator {
        match self {
            Self::Sqlite => &SQLITE_MIGRATIONS,
            Self::Postgres => &POSTGRES_MIGRATIONS,
        }
    }
}

/// Tasks, their event logs, steps and artifacts.
#[derive(Debug, Clone)]
pub struct Store {
    pub(crate) pool: AnyPool,
    backend: Backend,
    blobs: Arc<dyn Blobs>,
    /// The id and hash of the last audit row, once read: appends chain to it.
    pub(crate) audit_lock: std::sync::Arc<tokio::sync::Mutex<Option<(i64, String)>>>,
}

pub(crate) fn i64_of(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub(crate) fn u64_of(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn kind_of(e: &TaskEvent) -> &'static str {
    match e {
        TaskEvent::TaskStarted { .. } => "task_started",
        TaskEvent::StepStarted { .. } => "step_started",
        TaskEvent::Thought { .. } => "thought",
        TaskEvent::ActionProposed { .. } => "action_proposed",
        TaskEvent::ApprovalRequested { .. } => "approval_requested",
        TaskEvent::ApprovalResolved { .. } => "approval_resolved",
        TaskEvent::ActionExecuted { .. } => "action_executed",
        TaskEvent::Observation { .. } => "observation",
        TaskEvent::LlmUsage { .. } => "llm_usage",
        TaskEvent::SystemHint { .. } => "system_hint",
        TaskEvent::PlanUpdated { .. } => "plan_updated",
        TaskEvent::Paused { .. } => "paused",
        TaskEvent::Resumed { .. } => "resumed",
        TaskEvent::Evaluation { .. } => "evaluation",
        TaskEvent::InjectionSuspected { .. } => "injection_suspected",
        TaskEvent::Takeover { .. } => "takeover",
        TaskEvent::TaskFinished { .. } => "task_finished",
    }
}

const SUMMARY_COLUMNS: &str = "id, parent_id, kind, prompt, state, answer, failure_json, \
     created_ms, started_ms, finished_ms, steps, tokens_in, tokens_out, cost_usd";

fn summary_of(row: &AnyRow) -> Result<TaskSummary> {
    let id: String = row.try_get("id")?;
    let state: String = row.try_get("state")?;
    let failure: Option<String> = row.try_get("failure_json")?;
    let parent: Option<String> = row.try_get("parent_id")?;
    let kind: String = row.try_get("kind")?;
    Ok(TaskSummary {
        id: TaskId::from_str(&id).map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        parent_id: parent.and_then(|p| TaskId::from_str(&p).ok()),
        kind: TaskKind::parse(&kind).unwrap_or_default(),
        prompt: row.try_get("prompt")?,
        state: TaskState::parse(&state).unwrap_or(TaskState::Failed),
        created_ms: u64_of(row.try_get("created_ms")?),
        started_ms: row.try_get::<Option<i64>, _>("started_ms")?.map(u64_of),
        finished_ms: row.try_get::<Option<i64>, _>("finished_ms")?.map(u64_of),
        steps: u32::try_from(row.try_get::<i64, _>("steps")?).unwrap_or(0),
        tokens_in: u64_of(row.try_get("tokens_in")?),
        tokens_out: u64_of(row.try_get("tokens_out")?),
        cost_usd: row.try_get("cost_usd")?,
        answer: row.try_get("answer")?,
        failure: failure.map(|f| serde_json::from_str(&f)).transpose()?,
    })
}

impl Store {
    /// Opens (or creates) `<dir>/rustpilot.db` and `<dir>/artifacts/`: one node.
    pub async fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let blobs = Arc::new(LocalBlobs::new(dir.join("artifacts"))?);
        Self::connect(&sqlite_url(&dir.join("rustpilot.db")), blobs).await
    }

    /// A database in memory (tests); files still go to `artifacts`.
    pub async fn open_in_memory(artifacts: PathBuf) -> Result<Self> {
        Self::connect("sqlite::memory:", Arc::new(LocalBlobs::new(artifacts)?)).await
    }

    /// Connects to `sqlite:<path>` (created when missing), `sqlite::memory:` or
    /// `postgres://…`, brings the schema up to date, and keeps files in `blobs`.
    pub async fn connect(url: &str, blobs: Arc<dyn Blobs>) -> Result<Self> {
        sqlx::any::install_default_drivers();
        let (backend, url) = if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            (Backend::Postgres, url.to_owned())
        } else if url == "sqlite::memory:" {
            (Backend::Sqlite, url.to_owned())
        } else if let Some(rest) = url.strip_prefix("sqlite:") {
            // Create the file when it is missing unless the URL says otherwise.
            let url = if rest.contains("mode=") {
                url.to_owned()
            } else if rest.contains('?') {
                format!("{url}&mode=rwc")
            } else {
                format!("{url}?mode=rwc")
            };
            (Backend::Sqlite, url)
        } else {
            return Err(StoreError::Url);
        };
        let options = match backend {
            Backend::Postgres => AnyPoolOptions::new().max_connections(16),
            // Every connection to `:memory:` is a new database: keep exactly one.
            Backend::Sqlite if url == "sqlite::memory:" => AnyPoolOptions::new()
                .max_connections(1)
                .min_connections(1)
                .idle_timeout(None)
                .max_lifetime(None)
                .after_connect(|c, _| Box::pin(sqlite_pragmas(c))),
            Backend::Sqlite => AnyPoolOptions::new()
                .max_connections(8)
                .after_connect(|c, _| Box::pin(sqlite_pragmas(c))),
        };
        let pool = options
            .acquire_timeout(Duration::from_secs(30))
            .connect(&url)
            .await?;
        backend.migrator().run(&pool).await?;
        Ok(Self {
            pool,
            backend,
            blobs,
            audit_lock: std::sync::Arc::default(),
        })
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    #[must_use]
    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Where the artifact bytes are.
    #[must_use]
    pub fn blobs(&self) -> &Arc<dyn Blobs> {
        &self.blobs
    }

    /// A query in this database's dialect. The text is constant SQL; values are bound.
    pub(crate) fn q<'a>(&self, sql: &str) -> sqlx::query::Query<'a, Any, AnyArguments> {
        sqlx::query(AssertSqlSafe(self.backend.sql(sql)))
    }

    /// Applies the migrations not yet applied ([`Self::connect`] does it too).
    pub async fn migrate(&self) -> Result<()> {
        self.backend.migrator().run(&self.pool).await?;
        Ok(())
    }

    /// Reverts the schema to migration `target` (0: nothing), for a downgrade to an older
    /// release. Data in the removed tables and columns is lost.
    pub async fn downgrade(&self, target: i64) -> Result<()> {
        self.backend.migrator().undo(&self.pool, target).await?;
        Ok(())
    }

    /// The version of the newest migration applied.
    pub async fn schema_version(&self) -> Result<i64> {
        let row = self
            .q("SELECT MAX(version) FROM _sqlx_migrations WHERE success = ?")
            .bind(true)
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get::<Option<i64>, _>(0)?.unwrap_or(0))
    }

    /// Writes a consistent copy of an SQLite database to `<dir>/rustpilot.db` while the
    /// server runs, and of the files to `<dir>/artifacts/` when they are on disk; [`Self::open`]
    /// opens the copy. PostgreSQL is backed up with `pg_dump` (docs/runbooks/backup.md).
    pub async fn backup(&self, dir: &Path) -> Result<()> {
        if self.backend != Backend::Sqlite {
            return Err(StoreError::Unsupported(
                "back up PostgreSQL with pg_dump (docs/runbooks/backup.md)",
            ));
        }
        std::fs::create_dir_all(dir)?;
        let db = dir.join("rustpilot.db");
        if db.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} exists", db.display()),
            )
            .into());
        }
        self.q("VACUUM INTO ?")
            .bind(db.to_string_lossy().into_owned())
            .execute(&self.pool)
            .await?;
        if let Some(root) = self.blobs.local_root() {
            let (from, to) = (root.to_path_buf(), dir.join("artifacts"));
            tokio::task::spawn_blocking(move || copy_tree(&from, &to))
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))??;
        }
        Ok(())
    }

    // ---- tasks -------------------------------------------------------------------------

    pub async fn create_task(&self, id: TaskId, spec: &TaskSpec, created_ms: u64) -> Result<()> {
        self.create_task_of(id, None, TaskKind::Agent, spec, created_ms)
            .await
    }

    /// A task of a kind, possibly the sub-task of `parent`.
    pub async fn create_task_of(
        &self,
        id: TaskId,
        parent: Option<TaskId>,
        kind: TaskKind,
        spec: &TaskSpec,
        created_ms: u64,
    ) -> Result<()> {
        self.q(
            "INSERT INTO tasks (id, parent_id, kind, prompt, state, spec_json, created_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id.to_string())
        .bind(parent.map(|p| p.to_string()))
        .bind(kind.as_str())
        .bind(&spec.prompt)
        .bind(TaskState::Queued.as_str())
        .bind(serde_json::to_string(spec)?)
        .bind(i64_of(created_ms))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ends a task the agent never finished (it could not start, or the server stopped).
    pub async fn fail_task(
        &self,
        id: TaskId,
        failure: &rp_core::FailureKind,
        at_ms: u64,
    ) -> Result<()> {
        let state = TaskState::of(&rp_core::TaskStatus::Failed {
            reason: failure.clone(),
        });
        self.q(
            "UPDATE tasks SET state = ?, failure_json = ?, finished_ms = ? \
             WHERE id = ? AND state NOT IN ('succeeded', 'failed', 'cancelled')",
        )
        .bind(state.as_str())
        .bind(serde_json::to_string(failure)?)
        .bind(i64_of(at_ms))
        .bind(id.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Marks every task that is not finished as failed; returns their ids. Run at start-up:
    /// a task the previous server process was running cannot go on.
    pub async fn fail_unfinished(&self, detail: &str, at_ms: u64) -> Result<Vec<TaskId>> {
        let failure = rp_core::FailureKind::Interrupted {
            detail: detail.to_owned(),
        };
        let ids = self.unfinished().await?;
        for id in &ids {
            self.fail_task(*id, &failure, at_ms).await?;
        }
        Ok(ids)
    }

    /// The tasks that are queued or running, oldest first.
    pub async fn unfinished(&self) -> Result<Vec<TaskId>> {
        let rows = self
            .q(
                "SELECT id FROM tasks WHERE state NOT IN ('succeeded', 'failed', 'cancelled') \
                ORDER BY created_ms, id",
            )
            .fetch_all(&self.pool)
            .await?;
        let mut ids = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id")?;
            if let Ok(id) = TaskId::from_str(&id) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    pub async fn task(&self, id: TaskId) -> Result<Option<(TaskSummary, TaskSpec, u64)>> {
        // Only constant text is spliced in; values are bound.
        let sql = format!("SELECT {SUMMARY_COLUMNS}, spec_json, last_seq FROM tasks WHERE id = ?");
        let row = self
            .q(&sql)
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let spec: String = row.try_get("spec_json")?;
        Ok(Some((
            summary_of(&row)?,
            serde_json::from_str(&spec)?,
            u64_of(row.try_get("last_seq")?),
        )))
    }

    /// The sub-tasks of a task, oldest first.
    pub async fn children(&self, parent: TaskId) -> Result<Vec<TaskSummary>> {
        let sql = format!("SELECT {SUMMARY_COLUMNS} FROM tasks WHERE parent_id = ? ORDER BY id");
        let rows = self
            .q(&sql)
            .bind(parent.to_string())
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(summary_of).collect()
    }

    /// Top-level tasks, newest first (sub-tasks are listed by [`Self::children`]).
    /// `cursor` is the `next_cursor` of the previous page.
    pub async fn list_tasks(
        &self,
        state: Option<TaskState>,
        query: Option<&str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<TaskList> {
        let limit = limit.clamp(1, 200);
        let mut sql = format!("SELECT {SUMMARY_COLUMNS} FROM tasks WHERE parent_id IS NULL");
        if state.is_some() {
            sql.push_str(" AND state = ?");
        }
        if query.is_some() {
            sql.push_str(" AND ");
            sql.push_str(self.backend.position());
            sql.push_str("(lower(prompt), lower(?)) > 0");
        }
        if cursor.is_some() {
            sql.push_str(" AND id < ?");
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        // Only the constant clauses above are spliced in; every value is bound.
        let mut q = self.q(&sql);
        if let Some(s) = state {
            q = q.bind(s.as_str());
        }
        if let Some(text) = query {
            q = q.bind(text.to_owned());
        }
        if let Some(c) = cursor {
            q = q.bind(c.to_owned());
        }
        let rows = q.bind(i64::from(limit) + 1).fetch_all(&self.pool).await?;
        let mut tasks = rows.iter().map(summary_of).collect::<Result<Vec<_>>>()?;
        let next_cursor = if tasks.len() > limit as usize {
            tasks.truncate(limit as usize);
            tasks.last().map(|t| t.id.to_string())
        } else {
            None
        };
        Ok(TaskList { tasks, next_cursor })
    }

    /// Moves a task that is running between `running`, `awaiting_approval` and `paused`;
    /// a task in another state is left alone.
    pub async fn set_live_state(&self, id: TaskId, state: TaskState) -> Result<()> {
        self.q("UPDATE tasks SET state = ? WHERE id = ? \
             AND state IN ('running', 'awaiting_approval', 'paused')")
            .bind(state.as_str())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn count_by_state(&self) -> Result<BTreeMap<String, u64>> {
        let rows = self
            .q("SELECT state, COUNT(*) AS n FROM tasks GROUP BY state")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| Ok((r.try_get("state")?, u64_of(r.try_get("n")?))))
            .collect()
    }

    // ---- events ------------------------------------------------------------------------

    /// Appends events (in order, possibly of several tasks) in one transaction, and updates
    /// the steps and the task rows they affect. An event already stored is skipped.
    pub async fn append_events(&self, events: &[EventEnvelope]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        let mut by_task: BTreeMap<TaskId, Vec<&EventEnvelope>> = BTreeMap::new();
        for e in events {
            by_task.entry(e.task_id).or_default().push(e);
        }
        for (task, list) in by_task {
            let id = task.to_string();
            let mut fresh = Vec::with_capacity(list.len());
            for e in list {
                let done = self.q(
                    "INSERT INTO events (task_id, seq, ts_ms, kind, payload_json) VALUES (?, ?, ?, ?, ?) \
                     ON CONFLICT (task_id, seq) DO NOTHING",
                )
                .bind(&id)
                .bind(i64_of(e.seq))
                .bind(i64_of(e.ts_ms))
                .bind(kind_of(&e.event))
                .bind(serde_json::to_string(e)?)
                .execute(&mut *tx)
                .await?;
                if done.rows_affected() == 1 {
                    fresh.push(e);
                }
            }
            if fresh.is_empty() {
                continue;
            }
            self.project(&mut tx, &id, &fresh).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Updates the steps and the task row from new events.
    async fn project(
        &self,
        tx: &mut sqlx::Transaction<'_, Any>,
        id: &str,
        events: &[&EventEnvelope],
    ) -> Result<()> {
        // Steps: load the touched ones, fold the events in, write them back.
        let mut touched: Vec<u32> = Vec::new();
        let mut steps: Vec<StepView> = Vec::new();
        for e in events {
            if let Some(step) = step_of(&e.event)
                && !touched.contains(&step)
            {
                touched.push(step);
                let row = self
                    .q("SELECT view_json FROM steps WHERE task_id = ? AND step = ?")
                    .bind(id)
                    .bind(i64::from(step))
                    .fetch_optional(&mut **tx)
                    .await?;
                if let Some(row) = row {
                    let json: String = row.try_get("view_json")?;
                    steps.push(serde_json::from_str(&json)?);
                }
            }
            apply_event(&mut steps, e);
        }
        for s in steps.iter().filter(|s| touched.contains(&s.step)) {
            self.q(
                "INSERT INTO steps (task_id, step, url, title, duration_ms, view_json) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (task_id, step) DO UPDATE SET url = excluded.url, title = excluded.title, \
                 duration_ms = excluded.duration_ms, view_json = excluded.view_json",
            )
            .bind(id)
            .bind(i64::from(s.step))
            .bind(&s.url)
            .bind(&s.title)
            .bind(s.duration_ms.map(i64_of))
            .bind(serde_json::to_string(s)?)
            .execute(&mut **tx)
            .await?;
        }

        // The task row.
        let (mut tokens_in, mut tokens_out, mut cost) = (0u64, 0u64, 0.0f64);
        let mut max_step = 0u32;
        let last_seq = events.iter().map(|e| e.seq).max().unwrap_or(0);
        for e in events {
            match &e.event {
                TaskEvent::LlmUsage {
                    input,
                    cache_read,
                    cache_write,
                    output,
                    cost_usd,
                    ..
                } => {
                    tokens_in += input + cache_read + cache_write;
                    tokens_out += output;
                    cost += cost_usd;
                }
                TaskEvent::StepStarted { step } => max_step = max_step.max(*step),
                _ => {}
            }
        }
        let max = self.backend.greatest();
        self.q(&format!(
            "UPDATE tasks SET tokens_in = tokens_in + ?, tokens_out = tokens_out + ?, \
             cost_usd = cost_usd + ?, steps = {max}(steps, ?), last_seq = {max}(last_seq, ?) \
             WHERE id = ?"
        ))
        .bind(i64_of(tokens_in))
        .bind(i64_of(tokens_out))
        .bind(cost)
        .bind(i64::from(max_step))
        .bind(i64_of(last_seq))
        .bind(id)
        .execute(&mut **tx)
        .await?;

        // State changes, in order.
        for e in events {
            let ts = i64_of(e.ts_ms);
            match &e.event {
                TaskEvent::TaskStarted { .. } => {
                    self.q("UPDATE tasks SET state = 'running', started_ms = ? WHERE id = ?")
                        .bind(ts)
                        .bind(id)
                        .execute(&mut **tx)
                        .await?;
                }
                TaskEvent::Paused { .. } | TaskEvent::Resumed { .. } => {
                    let state = if matches!(e.event, TaskEvent::Paused { .. }) {
                        TaskState::Paused
                    } else {
                        TaskState::Running
                    };
                    self.q("UPDATE tasks SET state = ? WHERE id = ?")
                        .bind(state.as_str())
                        .bind(id)
                        .execute(&mut **tx)
                        .await?;
                }
                TaskEvent::TaskFinished { status, answer, .. } => {
                    let failure = match status {
                        rp_core::TaskStatus::Failed { reason } => {
                            Some(serde_json::to_string(reason)?)
                        }
                        _ => None,
                    };
                    self.q(
                        "UPDATE tasks SET state = ?, answer = ?, failure_json = ?, finished_ms = ? WHERE id = ?",
                    )
                    .bind(TaskState::of(status).as_str())
                    .bind(answer)
                    .bind(failure)
                    .bind(ts)
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Events of a task with `seq > after_seq`, oldest first.
    pub async fn events(
        &self,
        id: TaskId,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<EventEnvelope>> {
        let rows = self
            .q("SELECT payload_json FROM events WHERE task_id = ? AND seq > ? ORDER BY seq LIMIT ?")
            .bind(id.to_string())
            .bind(i64_of(after_seq))
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| {
                Ok(serde_json::from_str(
                    &r.try_get::<String, _>("payload_json")?,
                )?)
            })
            .collect()
    }

    pub async fn steps(&self, id: TaskId) -> Result<Vec<StepView>> {
        let rows = self
            .q("SELECT view_json FROM steps WHERE task_id = ? ORDER BY step")
            .bind(id.to_string())
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| Ok(serde_json::from_str(&r.try_get::<String, _>("view_json")?)?))
            .collect()
    }

    // ---- research ----------------------------------------------------------------------

    /// Stores a finding; one already stored under its number is left alone.
    pub async fn add_finding(&self, task: TaskId, finding: &FindingView) -> Result<()> {
        self.q(
            "INSERT INTO findings (task_id, n, agent, created_ms, finding_json) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (task_id, n) DO NOTHING",
        )
        .bind(task.to_string())
        .bind(i64::from(finding.n))
        .bind(&finding.agent)
        .bind(i64_of(now_ms()))
        .bind(serde_json::to_string(finding)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The findings of a task, by number.
    pub async fn findings(&self, task: TaskId) -> Result<Vec<FindingView>> {
        let rows = self
            .q("SELECT finding_json FROM findings WHERE task_id = ? ORDER BY n")
            .bind(task.to_string())
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| {
                Ok(serde_json::from_str(
                    &r.try_get::<String, _>("finding_json")?,
                )?)
            })
            .collect()
    }

    /// Stores a task's report in one format (an artifact of kind `report_<format>`).
    pub async fn put_report(&self, task: TaskId, format: ReportFormat, text: &str) -> Result<()> {
        let kind = format!("report_{}", format.as_str());
        self.put_artifact(Some(task), &kind, format.mime(), text.as_bytes())
            .await?;
        Ok(())
    }

    /// The latest report of a task in a format.
    pub async fn report(&self, task: TaskId, format: ReportFormat) -> Result<Option<Artifact>> {
        let row = self
            .q("SELECT id FROM artifacts WHERE task_id = ? AND kind = ? ORDER BY id DESC LIMIT 1")
            .bind(task.to_string())
            .bind(format!("report_{}", format.as_str()))
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(r) => self.artifact(&r.try_get::<String, _>("id")?).await,
            None => Ok(None),
        }
    }

    // ---- artifacts ---------------------------------------------------------------------

    /// Stores a file under its SHA-256 (the same content is written once) and returns the
    /// new artifact's id.
    pub async fn put_artifact(
        &self,
        task: Option<TaskId>,
        kind: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<String> {
        let sha: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let key = format!("{}/{sha}", &sha[..2]);
        if !self.blobs.exists(&key).await? {
            self.blobs.put(&key, bytes).await?;
        }
        let id = uuid::Uuid::now_v7().to_string();
        self.q(
            "INSERT INTO artifacts (id, task_id, kind, sha256, mime, size, path, created_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(task.map(|t| t.to_string()))
        .bind(kind)
        .bind(&sha)
        .bind(mime)
        .bind(i64::try_from(bytes.len()).unwrap_or(i64::MAX))
        .bind(&key)
        .bind(i64_of(now_ms()))
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn artifact(&self, id: &str) -> Result<Option<Artifact>> {
        let row = self
            .q("SELECT id, task_id, kind, sha256, mime, size, path FROM artifacts WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(r) = row else { return Ok(None) };
        Ok(Some(Artifact {
            id: r.try_get("id")?,
            task_id: r.try_get("task_id")?,
            kind: r.try_get("kind")?,
            mime: r.try_get("mime")?,
            size: u64_of(r.try_get("size")?),
            sha256: r.try_get("sha256")?,
            key: r.try_get("path")?,
        }))
    }

    /// The bytes of an artifact.
    pub async fn read_artifact(&self, a: &Artifact) -> Result<Vec<u8>> {
        self.blobs.get(&a.key).await?.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("the file of artifact {} is missing", a.id),
            )
            .into()
        })
    }

    /// Deletes the screenshots of one task (`task`), or of every task taken before
    /// `before_ms`, or both conditions together. A file is removed once no artifact uses its
    /// content any more. Returns how many screenshots were deleted.
    pub async fn delete_screenshots(
        &self,
        task: Option<TaskId>,
        before_ms: Option<u64>,
    ) -> Result<u64> {
        let rows = self
            .q(
                "SELECT id, sha256, path FROM artifacts WHERE kind = 'screenshot' \
             AND (? IS NULL OR task_id = ?) AND (? IS NULL OR created_ms < ?)",
            )
            .bind(task.map(|t| t.to_string()))
            .bind(task.map(|t| t.to_string()))
            .bind(before_ms.map(i64_of))
            .bind(before_ms.map(i64_of))
            .fetch_all(&self.pool)
            .await?;
        let mut n = 0;
        for r in rows {
            let id: String = r.try_get("id")?;
            let sha: String = r.try_get("sha256")?;
            let key: String = r.try_get("path")?;
            let mut tx = self.pool.begin().await?;
            self.q("UPDATE steps SET screenshot_id = NULL WHERE screenshot_id = ?")
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            self.q("DELETE FROM artifacts WHERE id = ?")
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            let left: i64 = self
                .q("SELECT COUNT(*) FROM artifacts WHERE sha256 = ?")
                .bind(&sha)
                .fetch_one(&mut *tx)
                .await?
                .try_get(0)?;
            tx.commit().await?;
            if left == 0
                && let Err(e) = self.blobs.delete(&key).await
            {
                tracing::warn!(error = %e, "a deleted screenshot's file stays");
            }
            n += 1;
        }
        Ok(n)
    }

    /// Records the screenshot of a step.
    pub async fn set_screenshot(&self, id: TaskId, step: u32, artifact: &str) -> Result<()> {
        self.q(
            "INSERT INTO steps (task_id, step, screenshot_id, view_json) VALUES (?, ?, ?, ?) \
             ON CONFLICT (task_id, step) DO UPDATE SET screenshot_id = excluded.screenshot_id",
        )
        .bind(id.to_string())
        .bind(i64::from(step))
        .bind(artifact)
        .bind(serde_json::to_string(&StepView {
            step,
            ..StepView::default()
        })?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn screenshot(&self, id: TaskId, step: u32) -> Result<Option<Artifact>> {
        let row = self
            .q("SELECT screenshot_id FROM steps WHERE task_id = ? AND step = ?")
            .bind(id.to_string())
            .bind(i64::from(step))
            .fetch_optional(&self.pool)
            .await?;
        match row.and_then(|r| {
            r.try_get::<Option<String>, _>("screenshot_id")
                .ok()
                .flatten()
        }) {
            Some(a) => self.artifact(&a).await,
            None => Ok(None),
        }
    }
}

fn step_of(e: &TaskEvent) -> Option<u32> {
    match e {
        TaskEvent::StepStarted { step }
        | TaskEvent::Thought { step, .. }
        | TaskEvent::ActionProposed { step, .. }
        | TaskEvent::ApprovalResolved { step, .. }
        | TaskEvent::ActionExecuted { step, .. }
        | TaskEvent::Observation { step, .. }
        | TaskEvent::LlmUsage { step, .. }
        | TaskEvent::SystemHint { step, .. }
        | TaskEvent::InjectionSuspected { step, .. }
        | TaskEvent::Takeover { step, .. }
        | TaskEvent::PlanUpdated { step, .. } => Some(*step),
        _ => None,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// The URL of an SQLite file; `%`, `?` and `#` in the path are escaped.
fn sqlite_url(path: &Path) -> String {
    let p = path
        .to_string_lossy()
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    format!("sqlite:{p}?mode=rwc")
}

/// Set on every SQLite connection.
async fn sqlite_pragmas(c: &mut sqlx::AnyConnection) -> std::result::Result<(), sqlx::Error> {
    c.execute(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; \
         PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;",
    )
    .await?;
    Ok(())
}

/// Copies the files of a folder tree (not the temporary ones being written).
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let target = to.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() && !name.to_string_lossy().ends_with(".tmp") {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Backend;

    #[test]
    fn placeholders_are_numbered_for_postgres() {
        let sql = "SELECT '?' FROM t WHERE a = ? AND b IN (?, ?)";
        assert_eq!(Backend::Sqlite.sql(sql), sql);
        assert_eq!(
            Backend::Postgres.sql(sql),
            "SELECT '?' FROM t WHERE a = $1 AND b IN ($2, $3)"
        );
    }
}
