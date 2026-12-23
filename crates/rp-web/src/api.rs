//! REST calls to `/api/v1`.

use gloo_net::http::{Request, RequestBuilder, Response};
use rp_core::TaskId;
use rp_protocol::{
    API_PREFIX, ApprovalDecision, CSRF_HEADER, ControlAction, CreateTask, InboxItem, Login, Me,
    TaskDetail, TaskList, TaskState, TaskSummary,
};
use serde::de::DeserializeOwned;

use crate::auth;

/// A request that changes something: it carries the session's CSRF token.
fn change(builder: RequestBuilder) -> RequestBuilder {
    match auth::csrf() {
        Some(t) => builder.header(CSRF_HEADER, &t),
        None => builder,
    }
}

fn post(url: &str) -> RequestBuilder {
    change(Request::post(url))
}

/// The server's `{ "error": … }`, or the status.
async fn error_of(res: Response) -> String {
    let status = res.status();
    match res.json::<serde_json::Value>().await {
        Ok(v) => v["error"]
            .as_str()
            .map_or_else(|| format!("HTTP {status}"), str::to_owned),
        Err(_) => format!("HTTP {status}"),
    }
}

async fn read<T: DeserializeOwned>(res: Result<Response, gloo_net::Error>) -> Result<T, String> {
    let res = res.map_err(|e| format!("the server cannot be reached ({e})"))?;
    if res.status() == 401 {
        auth::signed_out();
    }
    if !res.ok() {
        return Err(error_of(res).await);
    }
    res.json::<T>().await.map_err(|e| e.to_string())
}

/// For answers without a body.
async fn done(res: Result<Response, gloo_net::Error>) -> Result<(), String> {
    let res = res.map_err(|e| format!("the server cannot be reached ({e})"))?;
    if res.status() == 401 {
        auth::signed_out();
    }
    if res.ok() {
        Ok(())
    } else {
        Err(error_of(res).await)
    }
}

/// Who is signed in; `Ok(None)` when nobody is.
pub async fn me() -> Result<Option<Me>, String> {
    let res = Request::get(&format!("{API_PREFIX}/auth/me"))
        .send()
        .await
        .map_err(|e| format!("the server cannot be reached ({e})"))?;
    if res.status() == 401 {
        return Ok(None);
    }
    if !res.ok() {
        return Err(error_of(res).await);
    }
    res.json::<Me>().await.map(Some).map_err(|e| e.to_string())
}

pub async fn login(username: &str, password: &str) -> Result<Me, String> {
    let res = Request::post(&format!("{API_PREFIX}/auth/login"))
        .json(&Login {
            username: username.to_owned(),
            password: password.to_owned(),
        })
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| format!("the server cannot be reached ({e})"))?;
    match res.status() {
        401 => Err("Wrong name or password.".into()),
        429 => Err("Too many attempts; wait a minute and try again.".into()),
        _ if !res.ok() => Err(error_of(res).await),
        _ => res.json::<Me>().await.map_err(|e| e.to_string()),
    }
}

pub async fn logout() -> Result<(), String> {
    done(post(&format!("{API_PREFIX}/auth/logout")).send().await).await
}

/// Every approval waiting, across tasks.
pub async fn inbox() -> Result<Vec<InboxItem>, String> {
    read(
        Request::get(&format!("{API_PREFIX}/approvals"))
            .send()
            .await,
    )
    .await
}

/// The page as it was when the approval was asked.
pub fn approval_screenshot_url(id: TaskId, approval: &str) -> String {
    format!(
        "{API_PREFIX}/tasks/{id}/approvals/{}/screenshot",
        encode(approval)
    )
}

fn encode(s: &str) -> String {
    String::from(js_sys::encode_uri_component(s))
}

pub async fn list_tasks(
    state: Option<TaskState>,
    query: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<TaskList, String> {
    let mut url = format!("{API_PREFIX}/tasks?limit={limit}");
    if let Some(s) = state {
        url.push_str(&format!("&status={}", s.as_str()));
    }
    if !query.trim().is_empty() {
        url.push_str(&format!("&q={}", encode(query.trim())));
    }
    if let Some(c) = cursor {
        url.push_str(&format!("&cursor={}", encode(c)));
    }
    read(Request::get(&url).send().await).await
}

pub async fn get_task(id: TaskId) -> Result<TaskDetail, String> {
    read(
        Request::get(&format!("{API_PREFIX}/tasks/{id}"))
            .send()
            .await,
    )
    .await
}

pub async fn create_task(req: &CreateTask) -> Result<TaskSummary, String> {
    let req = post(&format!("{API_PREFIX}/tasks"))
        .json(req)
        .map_err(|e| e.to_string())?;
    read(req.send().await).await
}

pub async fn control(id: TaskId, action: ControlAction) -> Result<(), String> {
    let verb = match action {
        ControlAction::Pause => "pause",
        ControlAction::Resume => "resume",
        ControlAction::Cancel => "cancel",
    };
    read::<TaskSummary>(
        post(&format!("{API_PREFIX}/tasks/{id}/{verb}"))
            .send()
            .await,
    )
    .await
    .map(|_| ())
}

pub async fn decide(id: TaskId, approval: &str, decision: &ApprovalDecision) -> Result<(), String> {
    let req = post(&format!(
        "{API_PREFIX}/tasks/{id}/approvals/{}",
        encode(approval)
    ))
    .json(decision)
    .map_err(|e| e.to_string())?;
    done(req.send().await).await
}

pub async fn children(id: TaskId) -> Result<Vec<TaskSummary>, String> {
    read::<rp_protocol::ChildList>(
        Request::get(&format!("{API_PREFIX}/tasks/{id}/children"))
            .send()
            .await,
    )
    .await
    .map(|l| l.tasks)
}

pub async fn findings(id: TaskId) -> Result<Vec<rp_protocol::FindingView>, String> {
    read::<rp_protocol::FindingList>(
        Request::get(&format!("{API_PREFIX}/tasks/{id}/findings"))
            .send()
            .await,
    )
    .await
    .map(|l| l.findings)
}

/// The address of a research task's report, as a download.
pub fn report_url(id: TaskId, format: rp_protocol::ReportFormat) -> String {
    format!("{API_PREFIX}/tasks/{id}/report/{}", format.as_str())
}

/// The address of a step's screenshot.
pub fn screenshot_url(id: TaskId, step: u32) -> String {
    format!("{API_PREFIX}/tasks/{id}/steps/{step}/screenshot")
}
