//! Origin checks: a web page from another site must not be able to drive the server, even
//! with the user's cookie (SameSite and the CSRF token stop that too; this is one more wall).

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::AppState;

/// `scheme://host[:port]` of an `Origin` header, without the scheme.
fn origin_authority(origin: &str) -> Option<&str> {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))?;
    Some(rest.trim_end_matches('/'))
}

/// Whether a request's `Origin` (if any) is the server itself or an allowed origin.
pub(crate) fn origin_allowed(headers: &HeaderMap, allowed: &[String]) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        // Not sent by a browser page (curl, tests): nothing to check.
        return true;
    };
    if allowed.iter().any(|a| a == origin) {
        return true;
    }
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    matches!((origin_authority(origin), host), (Some(o), Some(h)) if o.eq_ignore_ascii_case(h))
}

/// Refuses requests that change something, and WebSocket upgrades, from other origins.
pub(crate) async fn check_origin(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let changes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let upgrade = req.headers().contains_key(header::UPGRADE);
    if (changes || upgrade) && !origin_allowed(req.headers(), &state.config.allowed_origins) {
        return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(origin: Option<&str>, host: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        h
    }

    #[test]
    fn only_the_same_origin_passes() {
        let none: [String; 0] = [];
        assert!(origin_allowed(&headers(None, "127.0.0.1:7878"), &none));
        assert!(origin_allowed(
            &headers(Some("http://127.0.0.1:7878"), "127.0.0.1:7878"),
            &none
        ));
        assert!(!origin_allowed(
            &headers(Some("https://evil.example"), "127.0.0.1:7878"),
            &none
        ));
        assert!(!origin_allowed(
            &headers(Some("http://127.0.0.1:7879"), "127.0.0.1:7878"),
            &none
        ));
        assert!(!origin_allowed(
            &headers(Some("null"), "127.0.0.1:7878"),
            &none
        ));
        assert!(origin_allowed(
            &headers(Some("http://localhost:8080"), "127.0.0.1:7878"),
            &["http://localhost:8080".to_owned()]
        ));
    }
}
