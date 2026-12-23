//! REST routes under `/api/v1`.

use std::str::FromStr as _;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rp_core::{ApprovalAnswer, TaskId};
use rp_protocol::{
    ApprovalDecision, ChildList, ControlAction, CreateTask, EventPage, FindingList, Health,
    InboxItem, PendingApproval, ReportFormat, Role, StepView, TaskDetail, TaskList, TaskState,
    TaskSummary,
};
use rp_store::Principal;
use serde::Deserialize;
use utoipa::IntoParams;

use crate::AppState;
use crate::approvals::{Decision, Refused};
use crate::auth::{Auth, audit, require};
use crate::error::ApiError;

type ApiResult<T> = Result<T, ApiError>;

fn task_id(raw: &str) -> ApiResult<TaskId> {
    TaskId::from_str(raw).map_err(|_| ApiError::NotFound)
}

async fn summary(state: &AppState, id: TaskId) -> ApiResult<TaskSummary> {
    state
        .store
        .task(id)
        .await?
        .map(|(s, _, _)| s)
        .ok_or(ApiError::NotFound)
}

/// Create a task; it starts as soon as a slot is free.
#[utoipa::path(post, path = "/api/v1/tasks", tag = "tasks", request_body = CreateTask,
    responses((status = 201, body = TaskSummary), (status = 400, description = "Invalid request")))]
pub(crate) async fn create_task(
    State(state): State<AppState>,
    Auth(p): Auth,
    Json(req): Json<CreateTask>,
) -> ApiResult<(StatusCode, Json<TaskSummary>)> {
    require(&p, Role::Operator)?;
    let task = state.runner.submit(req).await?;
    let id = task.id.to_string();
    let prompt: String = task.prompt.chars().take(200).collect();
    audit(&state, &p.actor(), "task.created", Some(&id), &prompt).await;
    Ok((StatusCode::CREATED, Json(task)))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListQuery {
    /// Only tasks in this state (queued, running, awaiting_approval, paused, succeeded,
    /// failed, cancelled).
    status: Option<String>,
    /// Only tasks whose prompt contains this text.
    q: Option<String>,
    /// `next_cursor` of the previous page.
    cursor: Option<String>,
    /// Page size (1–200, default 50).
    limit: Option<u32>,
}

/// List tasks, newest first.
#[utoipa::path(get, path = "/api/v1/tasks", tag = "tasks", params(ListQuery),
    responses((status = 200, body = TaskList), (status = 400, description = "Unknown state")))]
pub(crate) async fn list_tasks(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<TaskList>> {
    let filter = match q.status.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => Some(
            TaskState::parse(s)
                .ok_or_else(|| ApiError::BadRequest(format!("unknown state `{s}`")))?,
        ),
        None => None,
    };
    let query = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let cursor = q.cursor.as_deref().filter(|s| !s.is_empty());
    let list = state
        .store
        .list_tasks(filter, query, cursor, q.limit.unwrap_or(50))
        .await?;
    Ok(Json(list))
}

/// One task with its spec and pending approvals.
#[utoipa::path(get, path = "/api/v1/tasks/{id}", tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 200, body = TaskDetail), (status = 404)))]
pub(crate) async fn get_task(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<TaskDetail>> {
    let id = task_id(&id)?;
    let (summary, spec, stored_seq) = state.store.task(id).await?.ok_or(ApiError::NotFound)?;
    let live_seq = state.hub.channel(id).map_or(0, |c| c.last_seq());
    Ok(Json(TaskDetail {
        summary,
        spec,
        pending_approvals: state.approvals.list(id),
        last_seq: stored_seq.max(live_seq),
    }))
}

/// The steps of a task, built from its events.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/steps", tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 200, body = Vec<StepView>), (status = 404)))]
pub(crate) async fn get_steps(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<StepView>>> {
    let id = task_id(&id)?;
    summary(&state, id).await?;
    Ok(Json(state.store.steps(id).await?))
}

/// The sub-tasks of a task (the researchers of a research task), oldest first.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/children", tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 200, body = ChildList), (status = 404)))]
pub(crate) async fn get_children(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<ChildList>> {
    let id = task_id(&id)?;
    summary(&state, id).await?;
    Ok(Json(ChildList {
        tasks: state.store.children(id).await?,
    }))
}

/// The findings of a research task, by number.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/findings", tag = "tasks",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 200, body = FindingList), (status = 404)))]
pub(crate) async fn get_findings(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<FindingList>> {
    let id = task_id(&id)?;
    summary(&state, id).await?;
    Ok(Json(FindingList {
        findings: state.store.findings(id).await?,
    }))
}

/// The report of a research task, as a file to download.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/report/{format}", tag = "tasks",
    params(("id" = String, Path, description = "Task id"),
        ("format" = String, Path, description = "md, json or csv")),
    responses((status = 200, description = "The report"),
        (status = 404, description = "No such task, format or report yet")))]
pub(crate) async fn get_report(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path((id, format)): Path<(String, String)>,
) -> ApiResult<Response> {
    let id = task_id(&id)?;
    let format = ReportFormat::parse(&format).ok_or(ApiError::NotFound)?;
    let a = state
        .store
        .report(id, format)
        .await?
        .ok_or(ApiError::NotFound)?;
    let bytes = state
        .store
        .read_artifact(&a)
        .await
        .map_err(|_| ApiError::NotFound)?;
    // Always a download (never shown inline), with its real type for API clients.
    let mut resp = file_response(bytes, format.mime());
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.mime()),
    );
    let name = format!("attachment; filename=\"report-{id}.{}\"", format.as_str());
    if let Ok(v) = HeaderValue::from_str(&name) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(resp)
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct EventsQuery {
    /// Only events with a larger sequence number.
    after_seq: Option<u64>,
    /// Page size (1–1000, default 500).
    limit: Option<u32>,
}

/// The event log of a task.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/events", tag = "tasks",
    params(("id" = String, Path, description = "Task id"), EventsQuery),
    responses((status = 200, body = EventPage), (status = 404)))]
pub(crate) async fn get_events(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path(id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> ApiResult<Json<EventPage>> {
    let id = task_id(&id)?;
    summary(&state, id).await?;
    let after = q.after_seq.unwrap_or(0);
    let limit = q.limit.unwrap_or(500).clamp(1, 1000);
    // A running task's newest events may not be stored yet: its live log is complete.
    let events = match state.hub.channel(id) {
        Some(ch) => ch.events_after(after, limit as usize),
        None => state.store.events(id, after, limit).await?,
    };
    let next_after_seq = (events.len() == limit as usize)
        .then(|| events.last().map(|e| e.seq))
        .flatten();
    Ok(Json(EventPage {
        events,
        next_after_seq,
    }))
}

/// Applies a control action and returns the task as it is now.
pub(crate) async fn control(
    state: &AppState,
    p: &Principal,
    id: TaskId,
    action: ControlAction,
) -> ApiResult<TaskSummary> {
    require(p, Role::Operator)?;
    let task = summary(state, id).await?;
    let Some(control) = state.runner.control(id) else {
        return Err(ApiError::Conflict(format!(
            "the task is {} and cannot be changed",
            task.state.as_str()
        )));
    };
    let ok = match action {
        ControlAction::Pause => control.pause(),
        ControlAction::Resume => control.resume(),
        ControlAction::Cancel => {
            control.cancel();
            true
        }
    };
    if !ok {
        return Err(ApiError::Conflict("the task is being cancelled".into()));
    }
    let what = match action {
        ControlAction::Pause => "task.paused",
        ControlAction::Resume => "task.resumed",
        ControlAction::Cancel => "task.cancelled",
    };
    audit(state, &p.actor(), what, Some(&id.to_string()), "").await;
    Ok(task)
}

/// Pause before the next step.
#[utoipa::path(post, path = "/api/v1/tasks/{id}/pause", tag = "control",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 202, body = TaskSummary), (status = 404), (status = 409, description = "The task has finished")))]
pub(crate) async fn pause(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<TaskSummary>)> {
    let t = control(&state, &p, task_id(&id)?, ControlAction::Pause).await?;
    Ok((StatusCode::ACCEPTED, Json(t)))
}

/// Resume a paused task.
#[utoipa::path(post, path = "/api/v1/tasks/{id}/resume", tag = "control",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 202, body = TaskSummary), (status = 404), (status = 409, description = "The task has finished")))]
pub(crate) async fn resume(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<TaskSummary>)> {
    let t = control(&state, &p, task_id(&id)?, ControlAction::Resume).await?;
    Ok((StatusCode::ACCEPTED, Json(t)))
}

/// Cancel a queued, running or paused task.
#[utoipa::path(post, path = "/api/v1/tasks/{id}/cancel", tag = "control",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 202, body = TaskSummary), (status = 404), (status = 409, description = "The task has finished")))]
pub(crate) async fn cancel(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<TaskSummary>)> {
    let t = control(&state, &p, task_id(&id)?, ControlAction::Cancel).await?;
    Ok((StatusCode::ACCEPTED, Json(t)))
}

/// Approvals the agent is waiting for.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/approvals", tag = "control",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 200, body = Vec<PendingApproval>), (status = 404)))]
pub(crate) async fn list_approvals(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<PendingApproval>>> {
    let id = task_id(&id)?;
    summary(&state, id).await?;
    Ok(Json(state.approvals.list(id)))
}

/// Takes a user's decision on an approval (REST and WebSocket).
pub(crate) fn decide_approval(
    state: &AppState,
    p: &Principal,
    id: TaskId,
    approval: &str,
    d: ApprovalDecision,
) -> ApiResult<()> {
    require(p, Role::Operator)?;
    let decision = Decision {
        answer: ApprovalAnswer {
            approved: d.approve,
            value: d.value,
            note: d.note,
        },
        actor: p.actor(),
    };
    match state.approvals.decide(id, approval, decision) {
        Ok(()) => Ok(()),
        Err(Refused::NoSuchApproval) => Err(ApiError::NotFound),
        Err(Refused::Invalid(why)) => Err(ApiError::BadRequest(why)),
    }
}

/// Approve or refuse an action, optionally with a changed value and a note for the agent.
#[utoipa::path(post, path = "/api/v1/tasks/{id}/approvals/{approval_id}", tag = "control",
    params(("id" = String, Path, description = "Task id"), ("approval_id" = String, Path, description = "Approval id")),
    request_body = ApprovalDecision,
    responses((status = 204), (status = 400, description = "Invalid value or note"),
        (status = 403, description = "Viewers cannot decide"),
        (status = 404, description = "No such pending approval")))]
pub(crate) async fn decide(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path((id, approval)): Path<(String, String)>,
    Json(d): Json<ApprovalDecision>,
) -> ApiResult<StatusCode> {
    decide_approval(&state, &p, task_id(&id)?, &approval, d)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Every approval waiting, across tasks, oldest first.
#[utoipa::path(get, path = "/api/v1/approvals", tag = "control",
    responses((status = 200, body = Vec<InboxItem>)))]
pub(crate) async fn inbox(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
) -> ApiResult<Json<Vec<InboxItem>>> {
    let mut out = Vec::new();
    for (task_id, approval) in state.approvals.inbox() {
        let prompt = state
            .store
            .task(task_id)
            .await?
            .map(|(s, _, _)| s.prompt)
            .unwrap_or_default();
        out.push(InboxItem {
            task_id,
            prompt,
            approval,
        });
    }
    Ok(Json(out))
}

/// The page as it was when the approval was asked, the element outlined in red.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/approvals/{approval_id}/screenshot", tag = "artifacts",
    params(("id" = String, Path, description = "Task id"), ("approval_id" = String, Path, description = "Approval id")),
    responses((status = 200, content_type = "image/jpeg", description = "JPEG"), (status = 404)))]
pub(crate) async fn approval_screenshot(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path((id, approval)): Path<(String, String)>,
) -> ApiResult<Response> {
    let id = task_id(&id)?;
    let artifact = state
        .approvals
        .screenshot(id, &approval)
        .ok_or(ApiError::NotFound)?;
    let a = state
        .store
        .artifact(&artifact)
        .await?
        .ok_or(ApiError::NotFound)?;
    let bytes = state
        .store
        .read_artifact(&a)
        .await
        .map_err(|_| ApiError::NotFound)?;
    Ok(file_response(bytes, &a.mime))
}

fn file_response(bytes: Vec<u8>, mime: &str) -> Response {
    // Only types a browser shows safely; anything else is a download.
    let inline = matches!(mime, "image/jpeg" | "image/png" | "image/webp");
    let mut r = (StatusCode::OK, bytes).into_response();
    let h = r.headers_mut();
    let content_type = if inline {
        mime
    } else {
        "application/octet-stream"
    };
    if let Ok(v) = HeaderValue::from_str(content_type) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if !inline {
        h.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400, immutable"),
    );
    r
}

/// The screenshot taken after a step.
#[utoipa::path(get, path = "/api/v1/tasks/{id}/steps/{step}/screenshot", tag = "artifacts",
    params(("id" = String, Path, description = "Task id"), ("step" = u32, Path, description = "Step number")),
    responses((status = 200, content_type = "image/jpeg", description = "JPEG"), (status = 404)))]
pub(crate) async fn screenshot(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path((id, step)): Path<(String, u32)>,
) -> ApiResult<Response> {
    let id = task_id(&id)?;
    let artifact = state
        .store
        .screenshot(id, step)
        .await?
        .ok_or(ApiError::NotFound)?;
    let bytes = state
        .store
        .read_artifact(&artifact)
        .await
        .map_err(|_| ApiError::NotFound)?;
    Ok(file_response(bytes, &artifact.mime))
}

/// Deletes every screenshot of a task (the steps and events are kept).
#[utoipa::path(delete, path = "/api/v1/tasks/{id}/screenshots", tag = "artifacts",
    params(("id" = String, Path, description = "Task id")),
    responses((status = 200, description = "How many screenshots were deleted"), (status = 404)))]
pub(crate) async fn delete_screenshots(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    require(&p, Role::Operator)?;
    let id = task_id(&id)?;
    state.store.task(id).await?.ok_or(ApiError::NotFound)?;
    let deleted = state.store.delete_screenshots(Some(id), None).await?;
    audit(
        &state,
        &p.actor(),
        "screenshots.deleted",
        Some(&id.to_string()),
        &format!("{deleted} deleted"),
    )
    .await;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

/// A stored file by id.
#[utoipa::path(get, path = "/api/v1/artifacts/{id}", tag = "artifacts",
    params(("id" = String, Path, description = "Artifact id")),
    responses((status = 200, description = "The file"), (status = 404)))]
pub(crate) async fn artifact(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err(ApiError::NotFound);
    }
    let a = state.store.artifact(&id).await?.ok_or(ApiError::NotFound)?;
    let bytes = state
        .store
        .read_artifact(&a)
        .await
        .map_err(|_| ApiError::NotFound)?;
    Ok(file_response(bytes, &a.mime))
}

/// Liveness and load.
#[utoipa::path(get, path = "/api/v1/health", tag = "operations",
    responses((status = 200, body = Health)))]
pub(crate) async fn health(State(state): State<AppState>) -> Json<Health> {
    Json(Health {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        running: state.runner.running.load(Ordering::SeqCst),
        queued: state.runner.queued.load(Ordering::SeqCst),
    })
}

/// Prometheus metrics.
#[utoipa::path(get, path = "/api/v1/metrics", tag = "operations",
    responses((status = 200, content_type = "text/plain", description = "Prometheus text format")))]
pub(crate) async fn metrics(
    State(state): State<AppState>,
    Auth(_viewer): Auth,
) -> ApiResult<Response> {
    let mut out = String::new();
    out.push_str("# HELP rustpilot_tasks Tasks by state.\n# TYPE rustpilot_tasks gauge\n");
    let counts = state.store.count_by_state().await?;
    for s in TaskState::ALL {
        let n = counts.get(s.as_str()).copied().unwrap_or(0);
        out.push_str(&format!(
            "rustpilot_tasks{{state=\"{}\"}} {n}\n",
            s.as_str()
        ));
    }
    out.push_str(&format!(
        "# HELP rustpilot_ws_clients Open WebSocket connections.\n# TYPE rustpilot_ws_clients gauge\nrustpilot_ws_clients {}\n",
        state.ws_clients.load(Ordering::Relaxed)
    ));
    out.push_str(&format!(
        "# HELP rustpilot_events_written_total Events stored.\n# TYPE rustpilot_events_written_total counter\nrustpilot_events_written_total {}\n",
        state.hub.events_written.load(Ordering::Relaxed)
    ));
    state.hub.metrics.render(&mut out);
    if let Some(cluster) = &state.config.cluster {
        out.push_str(&crate::cluster::metrics(cluster).await);
    }
    let mut r = out.into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    Ok(r)
}
