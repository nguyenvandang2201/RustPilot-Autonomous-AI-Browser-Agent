//! Login, sessions with CSRF, API tokens, roles, the audit log, rate limits and HTTPS.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use common::{TempDir, TestServer, start_with};
use futures::{SinkExt as _, StreamExt as _};
use rp_protocol::{ClientMsg, Role, ServerMsg};
use rp_server::auth::hash_password;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tower::ServiceExt as _;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// What to send with a request.
#[derive(Default, Clone)]
struct As<'a> {
    token: Option<&'a str>,
    cookie: Option<&'a str>,
    csrf: Option<&'a str>,
}

async fn req(
    app: &axum::Router,
    who: As<'_>,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut r = Request::builder().method(method).uri(uri);
    if let Some(t) = who.token {
        r = r.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(c) = who.cookie {
        r = r.header(header::COOKIE, c);
    }
    if let Some(c) = who.csrf {
        r = r.header("x-csrf-token", c);
    }
    let body = match body {
        Some(b) => {
            r = r.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(r.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, headers, value)
}

const PASSWORD: &str = "a long enough password";

async fn server(dir: &TempDir, click: bool, timeout: Duration) -> TestServer {
    let t = start_with(dir.path(), 1, click, 5, 2, |c| {
        c.approval_timeout = timeout;
    })
    .await;
    for (name, role) in [
        ("admin", Role::Admin),
        ("op", Role::Operator),
        ("viewer", Role::Viewer),
    ] {
        let hash = hash_password(PASSWORD).unwrap();
        assert!(
            t.server
                .store()
                .create_user(name, &hash, role, 0)
                .await
                .unwrap()
        );
    }
    t
}

/// Signs in; returns the cookie header to send back and the CSRF token.
async fn login(app: &axum::Router, user: &str) -> (String, String) {
    let (status, headers, me) = req(
        app,
        As::default(),
        Method::POST,
        "/api/v1/auth/login",
        Some(json!({"username": user, "password": PASSWORD})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let set = headers[header::SET_COOKIE].to_str().unwrap().to_owned();
    for attr in ["HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(set.contains(attr), "{set}");
    }
    let cookie = set.split(';').next().unwrap().to_owned();
    (cookie, me["csrf_token"].as_str().unwrap().to_owned())
}

/// Creates an API token for `user` with `role`; returns its secret.
async fn token(app: &axum::Router, user: &str, role: &str) -> String {
    let (cookie, csrf) = login(app, user).await;
    let (status, _, t) = req(
        app,
        As {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..As::default()
        },
        Method::POST,
        "/api/v1/tokens",
        Some(json!({"name": format!("{user}-{role}"), "role": role})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{t}");
    t["token"].as_str().unwrap().to_owned()
}

async fn wait_state(app: &axum::Router, token: &str, id: &str, state: &str) {
    let started = Instant::now();
    loop {
        let (status, _, task) = req(
            app,
            bearer(token),
            Method::GET,
            &format!("/api/v1/tasks/{id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        if task["state"] == state {
            return;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "{task}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn bearer(t: &str) -> As<'_> {
    As {
        token: Some(t),
        ..As::default()
    }
}

#[tokio::test]
async fn nothing_but_health_and_login_works_without_credentials() {
    let dir = TempDir::new();
    let t = server(&dir, false, Duration::from_secs(30)).await;
    for (method, uri) in [
        (Method::GET, "/api/v1/tasks"),
        (Method::POST, "/api/v1/tasks"),
        (Method::GET, "/api/v1/approvals"),
        (Method::GET, "/api/v1/metrics"),
        (Method::GET, "/api/v1/audit"),
        (Method::GET, "/api/v1/auth/me"),
        (Method::GET, "/api/v1/artifacts/0190"),
        (Method::GET, "/ws"),
    ] {
        let (status, headers, _) = req(&t.app, As::default(), method.clone(), uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        assert!(headers.contains_key(header::WWW_AUTHENTICATE));
    }
    let (status, _, _) = req(&t.app, As::default(), Method::GET, "/api/v1/health", None).await;
    assert_eq!(status, StatusCode::OK);
    // A wrong token is refused even where none is needed.
    let (status, _, _) = req(
        &t.app,
        bearer("rpt_nope"),
        Method::GET,
        "/api/v1/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = req(
        &t.app,
        As {
            cookie: Some("rp_session=forged"),
            ..As::default()
        },
        Method::GET,
        "/api/v1/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sessions_need_the_csrf_token_to_change_anything() {
    let dir = TempDir::new();
    let t = server(&dir, false, Duration::from_secs(30)).await;
    let (status, _, _) = req(
        &t.app,
        As::default(),
        Method::POST,
        "/api/v1/auth/login",
        Some(json!({"username": "op", "password": "wrong password!!"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = req(
        &t.app,
        As::default(),
        Method::POST,
        "/api/v1/auth/login",
        Some(json!({"username": "nobody", "password": PASSWORD})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (cookie, csrf) = login(&t.app, "op").await;
    let session = As {
        cookie: Some(&cookie),
        ..As::default()
    };
    let (status, _, me) = req(
        &t.app,
        session.clone(),
        Method::GET,
        "/api/v1/auth/me",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["role"], "operator");
    assert_eq!(me["csrf_token"], csrf.as_str());

    let task = json!({"prompt": "find the price", "start_url": "https://shop.test/"});
    let (status, _, _) = req(
        &t.app,
        session.clone(),
        Method::POST,
        "/api/v1/tasks",
        Some(task.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no CSRF token");
    let wrong = As {
        csrf: Some("not-the-token"),
        ..session.clone()
    };
    let (status, _, _) = req(
        &t.app,
        wrong,
        Method::POST,
        "/api/v1/tasks",
        Some(task.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "wrong CSRF token");
    let with = As {
        csrf: Some(&csrf),
        ..session.clone()
    };
    let (status, _, created) = req(
        &t.app,
        with.clone(),
        Method::POST,
        "/api/v1/tasks",
        Some(task),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let (status, headers, _) = req(&t.app, with, Method::POST, "/api/v1/auth/logout", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let (status, _, _) = req(&t.app, session, Method::GET, "/api/v1/auth/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the session ended");
}

#[tokio::test]
async fn roles_limit_what_a_token_can_do() {
    let dir = TempDir::new();
    let t = server(&dir, true, Duration::from_secs(30)).await;
    let viewer = token(&t.app, "viewer", "viewer").await;
    let op = token(&t.app, "op", "operator").await;
    let admin = token(&t.app, "admin", "admin").await;

    // A token never gets more than its user.
    let (cookie, csrf) = login(&t.app, "viewer").await;
    let (status, _, _) = req(
        &t.app,
        As {
            cookie: Some(&cookie),
            csrf: Some(&csrf),
            ..As::default()
        },
        Method::POST,
        "/api/v1/tokens",
        Some(json!({"name": "more", "role": "admin"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let task = json!({"prompt": "buy the shirt", "start_url": "https://shop.test/"});
    let (status, _, _) = req(
        &t.app,
        bearer(&viewer),
        Method::POST,
        "/api/v1/tasks",
        Some(task.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a viewer cannot start tasks");
    let (status, _, created) = req(
        &t.app,
        bearer(&op),
        Method::POST,
        "/api/v1/tasks",
        Some(task),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["id"].as_str().unwrap().to_owned();

    // The click waits for approval: the task says so, and the inbox lists it.
    let started = Instant::now();
    let pending = loop {
        let (_, _, inbox) = req(
            &t.app,
            bearer(&viewer),
            Method::GET,
            "/api/v1/approvals",
            None,
        )
        .await;
        if let Some(item) = inbox.as_array().unwrap().first() {
            break item.clone();
        }
        assert!(started.elapsed() < Duration::from_secs(15), "no approval");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(pending["task_id"], id.as_str());
    assert_eq!(pending["prompt"], "buy the shirt");
    let aid = pending["approval"]["id"].as_str().unwrap().to_owned();
    assert_eq!(pending["approval"]["screenshot"], true);
    let (status, _, task) = req(
        &t.app,
        bearer(&viewer),
        Method::GET,
        &format!("/api/v1/tasks/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(task["state"], "awaiting_approval");
    let (status, headers, _) = req(
        &t.app,
        bearer(&viewer),
        Method::GET,
        &format!("/api/v1/tasks/{id}/approvals/{aid}/screenshot"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");

    let decide = format!("/api/v1/tasks/{id}/approvals/{aid}");
    let (status, _, _) = req(
        &t.app,
        bearer(&viewer),
        Method::POST,
        &decide,
        Some(json!({"approve": true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a viewer cannot approve");
    let (status, _, body) = req(
        &t.app,
        bearer(&op),
        Method::POST,
        &decide,
        Some(json!({"approve": true, "value": "x"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a click has no value to change: {body}"
    );
    let (status, _, _) = req(
        &t.app,
        bearer(&op),
        Method::POST,
        &decide,
        Some(json!({"approve": false, "note": "use the other shop"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    wait_state(&t.app, &op, &id, "succeeded").await;

    // Only an admin reads the audit log, and every decision is in it.
    let (status, _, _) = req(&t.app, bearer(&op), Method::GET, "/api/v1/audit", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let started = Instant::now();
    let lines = loop {
        let (status, _, page) = req(
            &t.app,
            bearer(&admin),
            Method::GET,
            &format!("/api/v1/audit?task_id={id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let lines: Vec<(String, String, String)> = page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["actor"].as_str().unwrap().to_owned(),
                    e["action"].as_str().unwrap().to_owned(),
                    e["detail"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        if lines.iter().any(|l| l.1 == "task.finished") {
            break lines;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "{lines:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let actions: Vec<&str> = lines.iter().rev().map(|l| l.1.as_str()).collect();
    assert_eq!(
        actions,
        [
            "task.created",
            "approval.requested",
            "approval.rejected",
            "task.finished"
        ],
        "{lines:?}"
    );
    let rejected = lines.iter().find(|l| l.1 == "approval.rejected").unwrap();
    assert_eq!(rejected.0, "op (token op-operator)");
    assert!(rejected.2.contains("use the other shop"));
    assert_eq!(t.server.store().verify_audit().await.unwrap(), None);

    let (status, headers, csv) = req(
        &t.app,
        bearer(&admin),
        Method::GET,
        "/api/v1/audit.csv",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    let csv = csv.as_str().unwrap();
    assert!(csv.starts_with("id,ts_ms,actor,action,task_id,detail\n"));
    assert!(csv.contains("approval.rejected"));
    let (status, _, _) = req(
        &t.app,
        bearer(&viewer),
        Method::GET,
        "/api/v1/audit.csv",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A revoked token stops working at once.
    let (_, _, mine) = req(&t.app, bearer(&op), Method::GET, "/api/v1/tokens", None).await;
    let tid = mine[0]["id"].as_str().unwrap().to_owned();
    assert!(mine[0].get("token").is_none(), "the secret is shown once");
    let (status, _, _) = req(
        &t.app,
        bearer(&viewer),
        Method::DELETE,
        &format!("/api/v1/tokens/{tid}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not the viewer's token");
    let (status, _, _) = req(
        &t.app,
        bearer(&op),
        Method::DELETE,
        &format!("/api/v1/tokens/{tid}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = req(&t.app, bearer(&op), Method::GET, "/api/v1/tasks", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_unanswered_approval_is_refused_and_logged() {
    let dir = TempDir::new();
    let t = server(&dir, true, Duration::from_millis(300)).await;
    let op = token(&t.app, "op", "operator").await;
    let admin = token(&t.app, "admin", "admin").await;
    let (_, _, created) = req(
        &t.app,
        bearer(&op),
        Method::POST,
        "/api/v1/tasks",
        Some(json!({"prompt": "buy", "start_url": "https://shop.test/"})),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    wait_state(&t.app, &op, &id, "succeeded").await;
    let started = Instant::now();
    loop {
        let (_, _, page) = req(
            &t.app,
            bearer(&admin),
            Method::GET,
            &format!("/api/v1/audit?task_id={id}"),
            None,
        )
        .await;
        let entries = page["entries"].as_array().unwrap();
        if let Some(e) = entries.iter().find(|e| e["action"] == "approval.timed_out") {
            assert_eq!(e["actor"], "system");
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "{page}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, _, events) = req(
        &t.app,
        bearer(&op),
        Method::GET,
        &format!("/api/v1/tasks/{id}/events"),
        None,
    )
    .await;
    let resolved = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "approval_resolved")
        .unwrap()
        .clone();
    assert_eq!(resolved["approved"], false);
}

#[tokio::test]
async fn logins_are_rate_limited() {
    let dir = TempDir::new();
    let t = server(&dir, false, Duration::from_secs(30)).await;
    let mut limited = false;
    for _ in 0..12 {
        let (status, headers, _) = req(
            &t.app,
            As::default(),
            Method::POST,
            "/api/v1/auth/login",
            Some(json!({"username": "op", "password": "guess guess guess"})),
        )
        .await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            assert!(headers.contains_key(header::RETRY_AFTER));
            limited = true;
            break;
        }
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(limited, "ten failed logins a minute at most");
    // Even the right password waits.
    let (status, _, _) = req(
        &t.app,
        As::default(),
        Method::POST,
        "/api/v1/auth/login",
        Some(json!({"username": "op", "password": PASSWORD})),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn the_websocket_needs_credentials_and_roles() {
    let dir = TempDir::new();
    let t = server(&dir, true, Duration::from_secs(30)).await;
    let viewer = token(&t.app, "viewer", "viewer").await;
    let op = token(&t.app, "op", "operator").await;
    let s = common::listen(t).await;

    let err = tokio_tungstenite::connect_async(s.ws_url())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("401"), "{err}");

    let connect = |tok: String| {
        let url = s.ws_url();
        async move {
            let mut r = url.into_client_request().unwrap();
            r.headers_mut()
                .insert("authorization", format!("Bearer {tok}").parse().unwrap());
            tokio_tungstenite::connect_async(r).await.unwrap().0
        }
    };
    let mut ws_viewer = connect(viewer.clone()).await;
    let mut ws_op = connect(op.clone()).await;

    let (_, _, created) = req(
        &s.app,
        bearer(&op),
        Method::POST,
        "/api/v1/tasks",
        Some(json!({"prompt": "buy", "start_url": "https://shop.test/"})),
    )
    .await;
    let id: rp_core::TaskId = created["id"].as_str().unwrap().parse().unwrap();
    for ws in [&mut ws_viewer, &mut ws_op] {
        ws.send(Message::Text(
            serde_json::to_string(&ClientMsg::Subscribe {
                task_id: id,
                after_seq: 0,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    }
    async fn approval_of(ws: &mut Ws) -> (String, u64) {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(15), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Text(t) = m
                && let Ok(ServerMsg::Approval { approval, .. }) = serde_json::from_str(t.as_str())
            {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                return (approval.id, now.saturating_sub(approval.created_ms));
            }
        }
    }
    let (aid, latency) = approval_of(&mut ws_viewer).await;
    println!("approval reached the WebSocket after {latency} ms");
    assert!(
        latency < 200,
        "the approval reached the UI after {latency} ms"
    );
    let (_, latency) = approval_of(&mut ws_op).await;
    assert!(
        latency < 200,
        "the approval reached the UI after {latency} ms"
    );

    let approve = |a: &str| {
        Message::Text(
            serde_json::to_string(&ClientMsg::Approve {
                task_id: id,
                approval_id: a.to_owned(),
                approve: true,
                value: None,
                note: None,
            })
            .unwrap()
            .into(),
        )
    };
    ws_viewer.send(approve(&aid)).await.unwrap();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(15), ws_viewer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(t) = m
            && let Ok(ServerMsg::Error { message }) = serde_json::from_str(t.as_str())
        {
            assert!(message.contains("operator"), "{message}");
            break;
        }
    }
    ws_op.send(approve(&aid)).await.unwrap();
    wait_state(&s.app, &op, &id.to_string(), "succeeded").await;
    drop((ws_viewer, ws_op));
    s.stop().await;
}

#[tokio::test]
async fn the_server_speaks_https() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio_rustls::rustls;

    let dir = TempDir::new();
    let t = server(&dir, false, Duration::from_secs(30)).await;
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let cert_path = dir.path().join("cert.pem");
    let key_path = dir.path().join("key.pem");
    std::fs::write(&cert_path, cert.cert.pem()).unwrap();
    std::fs::write(&key_path, cert.signing_key.serialize_pem()).unwrap();
    let tls = rp_server::tls::load_config(&cert_path, &key_path).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = tokio::spawn(async move {
        t.server
            .serve_tls(listener, tls, async move {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    // A connection that never finishes its handshake does not hold up the next one.
    let _stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut tls = connector.connect(name, tcp).await.unwrap();
    tls.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut answer = String::new();
    tls.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.contains("\"status\":\"ok\""), "{answer}");

    let _ = stop.send(());
    served.await.unwrap();
}
