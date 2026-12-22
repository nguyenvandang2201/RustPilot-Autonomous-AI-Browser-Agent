//! Who is asking: local accounts (argon2id), a session cookie with a CSRF token for the web
//! UI, and API tokens for scripts. Roles: viewer < operator < admin.
//!
//! - `Authorization: Bearer rpt_…` authenticates a script; no CSRF token is needed, since a
//!   browser never adds that header by itself.
//! - The `rp_session` cookie (HttpOnly, SameSite=Strict) authenticates the web UI. Every
//!   request that changes something must also carry the session's token in `X-CSRF-Token`.
//! - Without either, every route but `/health` and `/auth/login` answers 401.

use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::Duration;

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString};
use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use rp_protocol::{
    API_PREFIX, CSRF_HEADER, CreateToken, Login, Me, Role, SESSION_COOKIE, TokenInfo,
};
use rp_store::{NewToken, Principal, sha256_hex};
use serde::Deserialize;
use utoipa::IntoParams;

use crate::AppState;
use crate::error::ApiError;
use crate::rate::{client_ip, retry_secs};
use crate::runner::now_ms;

/// How the server checks who is asking.
#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// `false` treats every request as a local admin: only for a server bound to loopback
    /// (development and tests).
    pub required: bool,
    /// How long a session lasts after login.
    pub session_ttl: Duration,
    /// Adds `Secure` to the cookie (the server is reached over HTTPS).
    pub secure_cookie: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            required: true,
            session_ttl: Duration::from_secs(12 * 3600),
            secure_cookie: false,
        }
    }
}

impl AuthConfig {
    /// No login: every request acts as a local admin.
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            required: false,
            ..Self::default()
        }
    }
}

/// The principal of a server without login.
fn local_admin() -> Principal {
    Principal {
        username: "local".into(),
        role: Role::Admin,
        token: None,
        csrf_token: None,
    }
}

// ---- secrets ---------------------------------------------------------------------------

/// Hashes a password with argon2id (OWASP parameters: 19 MiB, 2 passes).
pub fn hash_password(password: &str) -> Result<String, String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| e.to_string())?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

/// Whether `password` matches a hash made by [`hash_password`].
#[must_use]
pub fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

/// The rules a new password must meet.
pub fn check_password(password: &str) -> Result<(), String> {
    let n = password.chars().count();
    if n < 12 {
        return Err("the password must have at least 12 characters".into());
    }
    if n > 1024 {
        return Err("the password is too long".into());
    }
    Ok(())
}

/// Names of 1–64 letters, digits, `.`, `_` or `-`.
#[must_use]
pub fn valid_username(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `bytes` random bytes, base64url without padding.
pub(crate) fn random_secret(bytes: usize) -> Result<String, ApiError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| ApiError::Internal(format!("random: {e}")))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf))
}

/// Compares in time that does not depend on where the inputs differ.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A hash to check against when the user does not exist, so both cases take as long.
fn dummy_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| hash_password("not a password of anyone").unwrap_or_default())
}

// ---- the middleware --------------------------------------------------------------------

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Routes anyone may call.
fn public(path: &str) -> bool {
    let Some(api) = path.strip_prefix(API_PREFIX) else {
        // The UI's files and the API reference; `/ws` needs a login.
        return path != "/ws";
    };
    matches!(api, "/health" | "/auth/login")
}

/// Finds the principal of a request and refuses what it may not do.
pub(crate) async fn authenticate(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_owned();
    if !state.config.auth.required {
        req.extensions_mut().insert(local_admin());
        return next.run(req).await;
    }
    let now = now_ms();
    let found = if let Some(token) = bearer(req.headers()) {
        match state.store.token(&sha256_hex(token.as_bytes()), now).await {
            Ok(Some(p)) => Some(p),
            Ok(None) if public(&path) => None,
            // A wrong token is an error even where none is needed: the client meant to use it.
            Ok(None) => return ApiError::Unauthorized.into_response(),
            Err(e) => return ApiError::Store(e).into_response(),
        }
    } else if let Some(sid) = cookie(req.headers(), SESSION_COOKIE) {
        match state.store.session(&sha256_hex(sid.as_bytes()), now).await {
            Ok(p) => p,
            Err(e) => return ApiError::Store(e).into_response(),
        }
    } else {
        None
    };
    match found {
        Some(p) => {
            let changes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
            if changes && let Some(expected) = &p.csrf_token {
                let sent = req.headers().get(CSRF_HEADER).and_then(|v| v.to_str().ok());
                if !sent.is_some_and(|s| same(s, expected)) {
                    return ApiError::Forbidden("missing or wrong CSRF token".into())
                        .into_response();
                }
            }
            req.extensions_mut().insert(p);
        }
        None if public(&path) => {}
        None => return ApiError::Unauthorized.into_response(),
    }
    next.run(req).await
}

/// The principal of a request (the middleware put it there).
pub(crate) struct Auth(pub Principal);

impl<S: Send + Sync> FromRequestParts<S> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        parts
            .extensions
            .get::<Principal>()
            .cloned()
            .map(Self)
            .ok_or(ApiError::Unauthorized)
    }
}

/// The peer address, when the request came over a socket.
pub(crate) struct Peer(pub Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for Peer {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(crate::rate::peer_of(&parts.extensions)))
    }
}

/// Refuses a principal below `role`.
pub(crate) fn require(p: &Principal, role: Role) -> Result<(), ApiError> {
    if p.role.allows(role) {
        Ok(())
    } else {
        Err(ApiError::Forbidden(format!(
            "this needs the {} role; {} has {}",
            role.as_str(),
            p.username,
            p.role.as_str()
        )))
    }
}

/// Writes a line to the audit log; a failure is logged, never shown to the client.
pub(crate) async fn audit(
    state: &AppState,
    actor: &str,
    action: &str,
    task: Option<&str>,
    detail: &str,
) {
    if let Err(e) = state
        .store
        .audit(now_ms(), actor, action, task, detail)
        .await
    {
        tracing::error!("audit log: {e}");
    }
}

// ---- routes ----------------------------------------------------------------------------

fn session_cookie(state: &AppState, value: &str, max_age: u64) -> Result<HeaderValue, ApiError> {
    let secure = if state.config.auth.secure_cookie {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .map_err(|e| ApiError::Internal(e.to_string()))
}

/// Sign in; sets the session cookie and returns the CSRF token.
#[utoipa::path(post, path = "/api/v1/auth/login", tag = "auth", request_body = Login,
    responses((status = 200, body = Me), (status = 401, description = "Wrong name or password"),
        (status = 429, description = "Too many attempts")))]
pub(crate) async fn login(
    State(state): State<AppState>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Json(req): Json<Login>,
) -> Result<Response, ApiError> {
    let ip = client_ip(&headers, peer, state.config.trust_proxy);
    let name = req.username.trim().to_owned();
    for (limiter, key) in [
        (&state.limits.login_ip, ip.map(|i| i.to_string())),
        (&state.limits.login_user, Some(name.to_lowercase())),
    ] {
        if let Some(k) = key
            && let Err(wait) = limiter.check(&k)
        {
            return Err(ApiError::TooManyRequests(retry_secs(wait)));
        }
    }
    let user = if valid_username(&name) {
        state.store.user(&name).await?
    } else {
        None
    };
    let hash = user
        .as_ref()
        .filter(|u| !u.disabled)
        .map_or_else(|| dummy_hash().to_owned(), |u| u.password_hash.clone());
    let password = req.password;
    let matches = tokio::task::spawn_blocking(move || verify_password(&password, &hash))
        .await
        .unwrap_or(false);
    let from = ip.map_or_else(|| "local".to_owned(), |i| i.to_string());
    let Some(user) = user.filter(|u| matches && !u.disabled) else {
        audit(&state, &name, "login.failed", None, &format!("from {from}")).await;
        return Err(ApiError::Unauthorized);
    };

    let sid = random_secret(32)?;
    let csrf = random_secret(32)?;
    let now = now_ms();
    let ttl = state.config.auth.session_ttl;
    let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    state
        .store
        .create_session(
            &sha256_hex(sid.as_bytes()),
            &user.username,
            &csrf,
            now,
            now.saturating_add(ttl_ms),
        )
        .await?;
    audit(
        &state,
        &user.username,
        "login.ok",
        None,
        &format!("from {from}"),
    )
    .await;
    let me = Me {
        username: user.username,
        role: user.role,
        csrf_token: Some(csrf),
    };
    let mut r = Json(me).into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie(&state, &sid, ttl.as_secs())?,
    );
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// End the session.
#[utoipa::path(post, path = "/api/v1/auth/logout", tag = "auth", responses((status = 204)))]
pub(crate) async fn logout(
    State(state): State<AppState>,
    Auth(p): Auth,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(sid) = cookie(&headers, SESSION_COOKIE) {
        state
            .store
            .delete_session(&sha256_hex(sid.as_bytes()))
            .await?;
        audit(&state, &p.actor(), "logout", None, "").await;
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut()
        .insert(header::SET_COOKIE, session_cookie(&state, "", 0)?);
    Ok(r)
}

/// Who is signed in, with the session's CSRF token.
#[utoipa::path(get, path = "/api/v1/auth/me", tag = "auth",
    responses((status = 200, body = Me), (status = 401)))]
pub(crate) async fn me(Auth(p): Auth) -> Response {
    let mut r = Json(Me {
        username: p.username,
        role: p.role,
        csrf_token: p.csrf_token,
    })
    .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct TokensQuery {
    /// Every user's tokens (admins only).
    all: Option<bool>,
}

/// API tokens: yours, or everyone's for an admin with `all=true`.
#[utoipa::path(get, path = "/api/v1/tokens", tag = "auth", params(TokensQuery),
    responses((status = 200, body = Vec<TokenInfo>)))]
pub(crate) async fn list_tokens(
    State(state): State<AppState>,
    Auth(p): Auth,
    Query(q): Query<TokensQuery>,
) -> Result<Json<Vec<TokenInfo>>, ApiError> {
    let all = q.all.unwrap_or(false);
    if all {
        require(&p, Role::Admin)?;
    }
    let user = (!all).then_some(p.username.as_str());
    Ok(Json(state.store.tokens(user).await?))
}

/// Create an API token for yourself. Its secret is in this answer only.
#[utoipa::path(post, path = "/api/v1/tokens", tag = "auth", request_body = CreateToken,
    responses((status = 201, body = TokenInfo), (status = 400), (status = 403)))]
pub(crate) async fn create_token(
    State(state): State<AppState>,
    Auth(p): Auth,
    Json(req): Json<CreateToken>,
) -> Result<(StatusCode, Json<TokenInfo>), ApiError> {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::BadRequest(
            "the name must have 1 to 64 characters".into(),
        ));
    }
    let role = req.role.unwrap_or(p.role);
    if !p.role.allows(role) {
        return Err(ApiError::Forbidden(format!(
            "a token cannot have more than your role ({})",
            p.role.as_str()
        )));
    }
    if !state.config.auth.required {
        return Err(ApiError::BadRequest(
            "the server runs without login: tokens are not used".into(),
        ));
    }
    let token = format!("rpt_{}", random_secret(32)?);
    let id = uuid::Uuid::now_v7().to_string();
    let created_ms = now_ms();
    state
        .store
        .create_token(&NewToken {
            id: &id,
            name,
            username: &p.username,
            role,
            token_sha256: &sha256_hex(token.as_bytes()),
            created_ms,
        })
        .await?;
    audit(
        &state,
        &p.actor(),
        "token.created",
        None,
        &format!("token {name} ({id}) with role {}", role.as_str()),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(TokenInfo {
            id,
            name: name.to_owned(),
            username: p.username,
            role,
            created_ms,
            last_used_ms: None,
            token: Some(token),
        }),
    ))
}

/// Revoke one of your tokens (an admin may revoke anyone's).
#[utoipa::path(delete, path = "/api/v1/tokens/{id}", tag = "auth",
    params(("id" = String, Path, description = "Token id")),
    responses((status = 204), (status = 404)))]
pub(crate) async fn revoke_token(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let owner = (!p.role.allows(Role::Admin)).then_some(p.username.as_str());
    if !state.store.revoke_token(&id, owner, now_ms()).await? {
        return Err(ApiError::NotFound);
    }
    audit(
        &state,
        &p.actor(),
        "token.revoked",
        None,
        &format!("token {id}"),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_hash_and_verify() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("correct horse batterY", &h));
        assert!(!verify_password("x", "not a hash"));
        assert!(check_password("short").is_err());
        assert!(check_password("long enough password").is_ok());
    }

    #[test]
    fn cookies_and_bearer_are_read() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; rp_session=abc; b=2".parse().unwrap());
        h.insert(header::AUTHORIZATION, "Bearer rpt_x".parse().unwrap());
        assert_eq!(cookie(&h, SESSION_COOKIE), Some("abc"));
        assert_eq!(cookie(&h, "c"), None);
        assert_eq!(bearer(&h), Some("rpt_x"));
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
    }

    #[test]
    fn only_health_login_and_the_ui_are_public() {
        assert!(public("/api/v1/health"));
        assert!(public("/api/v1/auth/login"));
        assert!(public("/"));
        assert!(public("/tasks/123"));
        assert!(public("/api/openapi.json"));
        assert!(!public("/ws"));
        assert!(!public("/api/v1/tasks"));
        assert!(!public("/api/v1/auth/me"));
        assert!(!public("/api/v1/metrics"));
    }

    #[test]
    fn names_are_checked() {
        assert!(valid_username("an.nguyen-2"));
        assert!(!valid_username(""));
        assert!(!valid_username("a b"));
        assert!(!valid_username("ă"));
    }
}
