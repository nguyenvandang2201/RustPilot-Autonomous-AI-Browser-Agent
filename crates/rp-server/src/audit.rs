//! The audit log: `GET /audit` (JSON pages) and `GET /audit.csv` (everything), admins only.

use axum::Json;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use rp_protocol::{AuditEntry, AuditPage, Role};
use serde::Deserialize;
use utoipa::IntoParams;

use crate::AppState;
use crate::auth::{Auth, require};
use crate::error::ApiError;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AuditQuery {
    /// Only lines about this task.
    task_id: Option<String>,
    /// `next_before` of the previous page.
    before: Option<i64>,
    /// Page size (1–1000, default 100).
    limit: Option<u32>,
}

/// The audit log, newest first.
#[utoipa::path(get, path = "/api/v1/audit", tag = "audit", params(AuditQuery),
    responses((status = 200, body = AuditPage), (status = 403)))]
pub(crate) async fn list(
    State(state): State<AppState>,
    Auth(p): Auth,
    Query(q): Query<AuditQuery>,
) -> Result<Json<AuditPage>, ApiError> {
    require(&p, Role::Admin)?;
    let task = q.task_id.as_deref().filter(|t| !t.is_empty());
    Ok(Json(
        state
            .store
            .audit_page(task, q.before, q.limit.unwrap_or(100))
            .await?,
    ))
}

/// One CSV field: quoted when it needs to be, and never read as a formula by a spreadsheet.
fn field(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_owned()
    };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

/// One line of the CSV export, with its newline.
pub fn csv_line(e: &AuditEntry) -> String {
    format!(
        "{},{},{},{},{},{}\n",
        e.id,
        e.ts_ms,
        field(&e.actor),
        field(&e.action),
        field(e.task_id.as_deref().unwrap_or("")),
        field(&e.detail)
    )
}

/// The whole audit log as CSV, oldest first.
#[utoipa::path(get, path = "/api/v1/audit.csv", tag = "audit",
    responses((status = 200, content_type = "text/csv", description = "id,ts_ms,actor,action,task_id,detail"), (status = 403)))]
pub(crate) async fn csv(
    State(state): State<AppState>,
    Auth(p): Auth,
) -> Result<Response, ApiError> {
    require(&p, Role::Admin)?;
    crate::auth::audit(&state, &p.actor(), "audit.exported", None, "").await;
    let store = state.store.clone();
    let stream = futures::stream::unfold(Some(0i64), move |after| {
        let store = store.clone();
        async move {
            let after = after?;
            let header = (after == 0).then(|| "id,ts_ms,actor,action,task_id,detail\n".to_owned());
            match store.audit_after(after, 1000).await {
                Ok(page) => {
                    let next = (page.len() == 1000).then(|| page.last().map_or(after, |e| e.id));
                    let mut chunk = header.unwrap_or_default();
                    for e in &page {
                        chunk.push_str(&csv_line(e));
                    }
                    Some((Ok::<_, std::io::Error>(chunk), next))
                }
                Err(e) => Some((Err(std::io::Error::other(e.to_string())), None)),
            }
        }
    });
    let mut r = Body::from_stream(stream).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"rustpilot-audit.csv\""),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_quoted_and_defused() {
        let e = AuditEntry {
            id: 3,
            ts_ms: 9,
            actor: "an".into(),
            action: "approval.rejected".into(),
            task_id: None,
            detail: "a1, note: say \"no\"\n=HYPERLINK(\"x\")".into(),
        };
        assert_eq!(
            csv_line(&e),
            "3,9,an,approval.rejected,,\"a1, note: say \"\"no\"\"\n=HYPERLINK(\"\"x\"\")\"\n"
        );
        assert_eq!(field("=1+1"), "'=1+1");
        assert_eq!(field("-2"), "'-2");
    }
}
