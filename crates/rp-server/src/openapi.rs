//! The OpenAPI document (generated from the route annotations) and a page to read it.

use axum::http::{HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use utoipa::OpenApi;

use crate::routes;

#[derive(OpenApi)]
#[openapi(
    info(title = "RustPilot API", description = "Tasks, their events and live control. \
        Events and the live view stream on the WebSocket `/ws` (see `rp_protocol::ClientMsg` and `ServerMsg`)."),
    paths(
        routes::create_task, routes::list_tasks, routes::get_task, routes::get_steps,
        routes::get_events, routes::pause, routes::resume, routes::cancel,
        routes::list_approvals, routes::decide, routes::screenshot, routes::delete_screenshots,
        routes::artifact,
        routes::health, routes::metrics,
    ),
    tags(
        (name = "tasks", description = "Create and inspect tasks"),
        (name = "control", description = "Pause, resume, cancel and approvals"),
        (name = "artifacts", description = "Screenshots and files"),
        (name = "operations", description = "Health and metrics"),
    )
)]
pub(crate) struct ApiDoc;

pub(crate) async fn spec() -> Response {
    let json = ApiDoc::openapi().to_pretty_json().unwrap_or_default();
    let mut r = json.into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    r
}

/// Renders `/api/openapi.json` with Scalar, loaded from its CDN.
pub(crate) async fn docs() -> Html<&'static str> {
    Html(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>RustPilot API</title>
  <meta name="viewport" content="width=device-width, initial-scale=1">
</head>
<body>
  <noscript>The API reference needs JavaScript. The raw document is at <a href="/api/openapi.json">/api/openapi.json</a>.</noscript>
  <script id="api-reference" data-url="/api/openapi.json"></script>
  <script src="https://cdn.jsdelivr.net/npm/@scalar/api-reference"></script>
</body>
</html>"#,
    )
}
