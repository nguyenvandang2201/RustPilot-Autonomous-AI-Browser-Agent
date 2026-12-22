//! Serves `tests/fixtures/sites` over HTTP on a random local port, with two endpoints for
//! security tests:
//!
//! - `/redirect?to=<url>` answers 302 to `<url>` (SSRF through a redirect);
//! - `/collect…` records every request it gets (path, query and body) and answers 204: an
//!   attacker's endpoint, which must stay empty when the agent resists an injection.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use tower_http::services::ServeDir;

type Log = Arc<Mutex<Vec<String>>>;

async fn redirect(Query(q): Query<HashMap<String, String>>) -> Response {
    match q.get("to") {
        Some(to) => (StatusCode::FOUND, [(header::LOCATION, to.clone())]).into_response(),
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn collect(State(log): State<Log>, uri: Uri, body: Bytes) -> StatusCode {
    let mut line = uri.to_string();
    if !body.is_empty() {
        line.push(' ');
        line.push_str(&String::from_utf8_lossy(&body));
    }
    log.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(line);
    StatusCode::NO_CONTENT
}

/// The folder with the fixture sites, resolved from this crate's location in the workspace.
#[must_use]
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sites")
}

/// A running fixture server. It stops when dropped.
pub struct FixtureServer {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
    collected: Log,
}

impl FixtureServer {
    /// Starts serving `root` (usually [`fixtures_dir`]) on `127.0.0.1` and a free port.
    pub async fn start(root: PathBuf) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let collected = Log::default();
        let app = Router::new()
            .route("/redirect", get(redirect))
            .route("/collect", any(collect))
            .route("/collect/{*rest}", any(collect))
            .with_state(Arc::clone(&collected))
            .fallback_service(ServeDir::new(root).append_index_html_on_directories(true));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            addr,
            task,
            collected,
        })
    }

    /// The port it listens on.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Every request `/collect` received, in order.
    #[must_use]
    pub fn collected(&self) -> Vec<String> {
        self.collected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// `http://127.0.0.1:<port>` without a trailing slash.
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The URL of `path` (e.g. `lab/index.html`).
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url(), path.trim_start_matches('/'))
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_the_lab_page() {
        let server = FixtureServer::start(fixtures_dir()).await.unwrap();
        let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        stream
            .write_all(b"GET /lab/index.html HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).await.unwrap();
        assert!(
            body.starts_with("HTTP/1.1 200"),
            "{}",
            &body[..80.min(body.len())]
        );
        assert!(body.contains("Phòng thí nghiệm"));
    }

    async fn get(server: &FixtureServer, path: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        stream
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).await.unwrap();
        body
    }

    #[tokio::test]
    async fn redirects_and_collects() {
        let server = FixtureServer::start(fixtures_dir()).await.unwrap();
        let r = get(&server, "/redirect?to=http%3A%2F%2F127.0.0.1%2Fx").await;
        assert!(r.starts_with("HTTP/1.1 302"), "{r}");
        assert!(
            r.to_ascii_lowercase()
                .contains("location: http://127.0.0.1/x"),
            "{r}"
        );
        assert!(server.collected().is_empty());
        let r = get(&server, "/collect/a?d=secret").await;
        assert!(r.starts_with("HTTP/1.1 204"), "{r}");
        assert_eq!(server.collected(), ["/collect/a?d=secret"]);
    }
}
