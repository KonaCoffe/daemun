//! Router tests over `oneshot`: auth, CSRF, headers, SPA fallback, error mapping.

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::response::IntoResponse;
use daemun_core::admins::AdminDb;
use daemun_core::api::{AdminError, RunMode};
use daemun_core::config::{Config, DataDir, WebConfig};
use daemun_server::admin::{AdminService, StartOptions};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::api::ApiError;

const PASSWORD: &str = "correct horse";

struct Fixture {
    _dir: tempfile::TempDir,
    data: DataDir,
    app: Router,
    cancel: CancellationToken,
}

async fn fixture(with_admin: bool) -> Fixture {
    fixture_with(with_admin, |_| {}).await
}

/// Like [`fixture`], with a chance to change the state before the router is built.
async fn fixture_with(with_admin: bool, tweak: impl FnOnce(&mut crate::Inner)) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data = DataDir::new(dir.path());
    let mut cfg = Config::default();
    cfg.server.listen_addr = "127.0.0.1".into();
    cfg.firewall.manage = false;
    cfg.web.terminal = true;
    cfg.save(&data).unwrap();
    if with_admin {
        let mut db = AdminDb::default();
        db.add("root", PASSWORD).unwrap();
        db.save(&data.admins_file()).unwrap();
    }
    let admin = AdminService::start(StartOptions {
        dir: data.clone(),
        port: Some(0),
        run_mode: RunMode::Foreground,
    })
    .await
    .unwrap();
    let cancel = CancellationToken::new();
    let mut state = crate::new_state(
        admin,
        &WebConfig::default(),
        false,
        Duration::ZERO,
        cancel.clone(),
        crate::Shared::new().0,
    );
    tweak(std::sync::Arc::get_mut(&mut state).expect("state not shared yet"));
    let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
    let app = crate::router(state).layer(MockConnectInfo(peer));
    Fixture {
        _dir: dir,
        data,
        app,
        cancel,
    }
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

async fn send(app: &Router, req: Request<Body>) -> Reply {
    let res = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = res.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_bytes().to_vec(),
    }
}

fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::get(path);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::empty()).unwrap()
}

fn json_req(
    method: &str,
    path: &str,
    body: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(t) = csrf {
        b = b.header("X-Daemun-CSRF", t);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

/// Logs in as root; returns the `name=value` cookie and the CSRF token.
async fn login(app: &Router) -> (String, String) {
    let body = format!(r#"{{"name":"root","password":"{PASSWORD}"}}"#);
    let r = send(
        app,
        json_req("POST", "/api/v1/auth/login", &body, None, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let set = r.headers[header::SET_COOKIE].to_str().unwrap().to_string();
    let cookie = set.split(';').next().unwrap().to_string();
    (cookie, r.json()["csrf"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn security_headers_on_pages_and_api() {
    let f = fixture(true).await;
    for path in ["/", "/users", "/api/v1/status"] {
        let r = send(&f.app, get(path, None)).await;
        let csp = r.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.starts_with("default-src 'self'"), "{path}: {csp}");
        assert!(!csp.contains("unsafe-inline"), "{path}: {csp}");
        assert_eq!(r.headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(r.headers[header::REFERRER_POLICY], "no-referrer");
    }
}

#[tokio::test]
async fn spa_fallback_serves_index_but_not_for_api_or_assets() {
    let f = fixture(true).await;
    for path in ["/", "/users", "/sessions/deep/link"] {
        let r = send(&f.app, get(path, None)).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        let ct = r.headers[header::CONTENT_TYPE].to_str().unwrap();
        assert!(ct.starts_with("text/html"), "{path}: {ct}");
    }
    let r = send(&f.app, get("/assets/missing-1234.js", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = send(&f.app, get("/api/v1/no-such-thing", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "not_found");
    assert_eq!(r.json()["reason"], "api_not_found");
    let r = send(&f.app, get("/api/other", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn language_packs_are_served_without_a_session() {
    let f = fixture(true).await;
    let r = send(&f.app, get("/i18n/langs.json", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    let langs = r.json();
    assert_eq!(langs[0]["lang"], "ko");
    assert!(langs.as_array().unwrap().iter().any(|l| l["lang"] == "en"));
    let r = send(&f.app, get("/i18n/en.json", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["계정"], "Accounts");
    let r = send(&f.app, get("/i18n/xx.json", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn api_needs_a_session() {
    let f = fixture(true).await;
    let r = send(&f.app, get("/api/v1/status", None)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json()["code"], "unauthorized");
    let r = send(&f.app, get("/api/v1/status", Some("daemun_session=forged"))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn session_state_reports_missing_admins() {
    let f = fixture(false).await;
    let r = send(&f.app, get("/api/v1/auth/session", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["admins_exist"], false);
    assert!(r.json()["csrf"].is_null());
}

#[tokio::test]
async fn login_sets_strict_cookie_and_session_survives_reload() {
    let f = fixture(true).await;
    let body = format!(r#"{{"name":"root","password":"{PASSWORD}"}}"#);
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/auth/login", &body, None, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let set = r.headers[header::SET_COOKIE].to_str().unwrap();
    assert!(set.contains("HttpOnly"), "{set}");
    assert!(set.contains("SameSite=Strict"), "{set}");
    assert!(
        !set.contains("Secure"),
        "plain HTTP must not set Secure: {set}"
    );
    let token = set.split(';').next().unwrap().split('=').nth(1).unwrap();
    assert_eq!(token.len(), 64, "256-bit token in hex");

    let (cookie, csrf) = login(&f.app).await;
    let r = send(&f.app, get("/api/v1/auth/session", Some(&cookie))).await;
    assert_eq!(r.json()["admin"], "root");
    assert_eq!(r.json()["csrf"], csrf.as_str());
    assert_eq!(
        r.json()["terminal"],
        false,
        "the terminal right is off by default"
    );
    let r = send(&f.app, get("/api/v1/status", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.json()["port"].is_u64());
}

#[tokio::test]
async fn wrong_password_is_refused_and_locks_out_after_five() {
    let f = fixture(true).await;
    let bad = r#"{"name":"root","password":"nope nope"}"#;
    for _ in 0..5 {
        let r = send(
            &f.app,
            json_req("POST", "/api/v1/auth/login", bad, None, None),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let good = format!(r#"{{"name":"root","password":"{PASSWORD}"}}"#);
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/auth/login", &good, None, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json()["code"], "too_many_attempts");
}

#[tokio::test]
async fn parallel_guesses_cannot_pass_the_lockout() {
    let f = fixture(true).await;
    let bad = r#"{"name":"root","password":"nope nope"}"#;
    let replies = futures_util::future::join_all((0..20).map(|_| {
        send(
            &f.app,
            json_req("POST", "/api/v1/auth/login", bad, None, None),
        )
    }))
    .await;
    let refused = replies
        .iter()
        .filter(|r| r.status == StatusCode::UNAUTHORIZED)
        .count();
    let locked = replies
        .iter()
        .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!((refused, locked), (5, 15));
}

#[tokio::test]
async fn state_changes_need_the_csrf_header() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let gate = r#"{"open":false}"#;
    let r = send(
        &f.app,
        json_req("PUT", "/api/v1/gate", gate, Some(&cookie), None),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["code"], "forbidden");
    assert_eq!(r.json()["reason"], "csrf_mismatch");
    let r = send(
        &f.app,
        json_req("PUT", "/api/v1/gate", gate, Some(&cookie), Some("0000")),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &f.app,
        json_req("PUT", "/api/v1/gate", gate, Some(&cookie), Some(&csrf)),
    )
    .await;
    assert_ne!(r.status, StatusCode::FORBIDDEN);
    assert_ne!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn bad_input_maps_to_invalid() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let req = Request::delete("/api/v1/sessions/abc")
        .header(header::COOKIE, &cookie)
        .header("X-Daemun-CSRF", &csrf)
        .body(Body::empty())
        .unwrap();
    let r = send(&f.app, req).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // The web console translates the reason and its params; the message stays English.
    let body = r.json();
    assert_eq!(body["code"], "invalid");
    assert_eq!(body["reason"], "invalid_session_id");
    assert_eq!(body["params"]["id"], "abc");
    assert_eq!(body["message"], "'abc' is not a session id");
    let r = send(
        &f.app,
        json_req("PUT", "/api/v1/port", "{", Some(&cookie), Some(&csrf)),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["reason"], "bad_request");
    assert!(r.json()["params"]["detail"].is_string());
}

#[tokio::test]
async fn logout_and_admin_removal_end_the_session() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let r = send(
        &f.app,
        json_req(
            "POST",
            "/api/v1/auth/logout",
            "",
            Some(&cookie),
            Some(&csrf),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(&f.app, get("/api/v1/status", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let (cookie, _) = login(&f.app).await;
    let mut db = AdminDb::load(&f.data.admins_file()).unwrap();
    db.remove("root").unwrap();
    db.add("other", PASSWORD).unwrap();
    db.save(&f.data.admins_file()).unwrap();
    let r = send(&f.app, get("/api/v1/status", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn on_loopback_only_loopback_host_names_are_answered() {
    let f = fixture(true).await;
    for (host, ok) in [
        ("127.0.0.1:8022", true),
        ("localhost:8022", true),
        ("[::1]:8022", true),
        ("LOCALHOST", true),
        ("evil.example:8022", false),
        ("127.0.0.1.evil.example", false),
    ] {
        let req = Request::get("/api/v1/auth/session")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        let r = send(&f.app, req).await;
        assert_eq!(r.status == StatusCode::OK, ok, "{host}: {}", r.status);
    }
}

#[tokio::test]
async fn a_new_admin_password_ends_the_old_sessions() {
    let f = fixture(true).await;
    let (cookie, _) = login(&f.app).await;
    let mut db = AdminDb::load(&f.data.admins_file()).unwrap();
    db.set_password("root", "another-long-password").unwrap();
    db.save(&f.data.admins_file()).unwrap();
    let r = send(&f.app, get("/api/v1/status", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn rights_as_wide_as_the_service_need_a_server_administrator() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let (c, t) = (Some(cookie.as_str()), Some(csrf.as_str()));
    let home = tempfile::tempdir().unwrap();
    let home = serde_json::to_string(home.path()).unwrap();
    let user = format!(
        r#"{{"name":"bob","password":"long-enough-pw","home":{home},"perm":"rwdm","shell":true}}"#
    );
    let share = format!(r#"{{"name":"c","kind":"local","path":{home}}}"#);
    let attempts = [
        ("POST", "/api/v1/users", user.as_str()),
        ("POST", "/api/v1/shares", share.as_str()),
    ];
    for (method, path, body) in attempts {
        let r = send(&f.app, json_req(method, path, body, c, t)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(r.json()["reason"], "needs_server_right", "{path}");
    }
    let mut db = AdminDb::load(&f.data.admins_file()).unwrap();
    db.set_rights("root", Some(true), None).unwrap();
    db.save(&f.data.admins_file()).unwrap();
    for (method, path, body) in attempts {
        let r = send(&f.app, json_req(method, path, body, c, t)).await;
        assert_eq!(
            r.status,
            StatusCode::CREATED,
            "{path}: {}",
            String::from_utf8_lossy(&r.body)
        );
    }
    // A shell, a home folder or agents for an existing account: the same right.
    db.set_rights("root", Some(false), None).unwrap();
    db.save(&f.data.admins_file()).unwrap();
    for body in [
        r#"{"shell":true}"#,
        r#"{"agents":["*"]}"#,
        // bob has a shell: his password is as good as one.
        r#"{"password":"taken-over-pw"}"#,
        r#"{"keys":[]}"#,
        r#"{"key_only":false}"#,
    ] {
        let r = send(&f.app, json_req("PATCH", "/api/v1/users/bob", body, c, t)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{body}");
    }
    let r = send(
        &f.app,
        json_req("PATCH", "/api/v1/users/bob", r#"{"enabled":false}"#, c, t),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "other changes stay open");
}

#[tokio::test]
async fn event_stream_ends_at_shutdown() {
    let f = fixture(true).await;
    let (cookie, _) = login(&f.app).await;
    let res = f
        .app
        .clone()
        .oneshot(get("/api/v1/events", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let body = tokio::spawn(res.into_body().collect());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!body.is_finished(), "stream stays open while running");
    f.cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), body)
        .await
        .expect("stream must end when the server shuts down")
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_share_secrets_never_come_back() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let (c, t) = (Some(cookie.as_str()), Some(csrf.as_str()));
    let body = r#"{"name":"far","kind":"sftp","host":"127.0.0.1","port":1,"user":"u",
        "connect_timeout":"1s","retries":0,
        "secrets":{"password":"pa55-word","key_passphrase":"kp-secret"}}"#;
    let r = send(&f.app, json_req("POST", "/api/v1/shares", body, c, t)).await;
    assert_eq!(
        r.status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&r.body)
    );

    // Options can change, but a password cannot be slipped in as an option.
    let r = send(
        &f.app,
        json_req(
            "PATCH",
            "/api/v1/shares/far",
            r#"{"opts":{"password":"x"}}"#,
            c,
            t,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = send(
        &f.app,
        json_req(
            "PATCH",
            "/api/v1/shares/far",
            r#"{"opts":{"root":"/out"}}"#,
            c,
            t,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    let r = send(&f.app, get("/api/v1/shares", c)).await;
    let text = String::from_utf8_lossy(&r.body).to_string();
    assert!(
        !text.contains("pa55-word") && !text.contains("kp-secret") && !text.contains("dpapi:"),
        "{text}"
    );
    let share = &r.json()[0];
    assert_eq!(share["has_password"], true);
    assert_eq!(share["root"], "/out");
    assert!(share.get("password").is_none());
    let saved = std::fs::read_to_string(f.data.shares_file()).unwrap();
    assert!(
        !saved.contains("pa55-word") && saved.contains("dpapi:"),
        "{saved}"
    );

    // Trust takes a SHA256 fingerprint and shows it back.
    let key = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let r = send(
        &f.app,
        json_req(
            "POST",
            "/api/v1/shares/far/trust",
            &format!(r#"{{"host_key":"{key}"}}"#),
            c,
            t,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(&f.app, get("/api/v1/shares", c)).await;
    assert_eq!(r.json()[0]["host_key"], key);
    let r = send(
        &f.app,
        json_req(
            "POST",
            "/api/v1/shares/far/trust",
            r#"{"host_key":"nope"}"#,
            c,
            t,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    f.cancel.cancel();
}

#[test]
fn admin_errors_map_to_http_status() {
    let cases = [
        (AdminError::NotFound("x".into()), StatusCode::NOT_FOUND),
        (AdminError::Conflict("x".into()), StatusCode::CONFLICT),
        (AdminError::Invalid("x".into()), StatusCode::BAD_REQUEST),
        (AdminError::Forbidden("x".into()), StatusCode::FORBIDDEN),
        (
            AdminError::NotImplemented("x".into()),
            StatusCode::NOT_IMPLEMENTED,
        ),
        (
            AdminError::Internal("x".into()),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];
    for (err, status) in cases {
        assert_eq!(ApiError::from(err).into_response().status(), status);
    }
}

#[test]
fn listen_address_rules() {
    let cfg = |listen: &str, tls: bool| WebConfig {
        listen: listen.into(),
        tls_cert: tls.then(|| "c.pem".into()),
        tls_key: tls.then(|| "k.pem".into()),
        ..WebConfig::default()
    };
    assert!(crate::check_listen(&cfg("127.0.0.1:8022", false)).is_ok());
    assert!(crate::check_listen(&cfg("[::1]:8022", false)).is_ok());
    assert!(crate::check_listen(&cfg("0.0.0.0:8022", false)).is_err());
    assert!(crate::check_listen(&cfg("10.0.0.5:8022", false)).is_err());
    assert!(crate::check_listen(&cfg("0.0.0.0:8022", true)).is_ok());
    assert!(crate::check_listen(&cfg("localhost:8022", false)).is_err());
    let half = WebConfig {
        tls_cert: Some("c.pem".into()),
        ..WebConfig::default()
    };
    assert!(crate::check_listen(&half).is_err());
    // Plain HTTP beyond loopback only on request, and never to paper over half a TLS pair.
    let http = |cfg: WebConfig| WebConfig {
        allow_http: true,
        ..cfg
    };
    assert!(crate::check_listen(&http(cfg("0.0.0.0:8022", false))).is_ok());
    assert!(crate::check_listen(&http(half)).is_err());
}

#[tokio::test]
async fn agents_add_list_rekey_remove() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let (c, t) = (Some(cookie.as_str()), Some(csrf.as_str()));
    let r = send(
        &f.app,
        json_req(
            "POST",
            "/api/v1/agents",
            r#"{"name":"srv01","address":"daemun.example"}"#,
            c,
            t,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let token = r.json()["token"].as_str().unwrap().to_string();
    let decoded = daemun_core::agents::Token::decode(&token).unwrap();
    assert_eq!(decoded.host, "daemun.example");
    assert!(r.json()["command"].as_str().unwrap().contains(&token));
    let r = send(&f.app, get("/api/v1/agents", c)).await;
    assert_eq!(r.json()[0]["name"], "srv01");
    assert_eq!(r.json()[0]["enrolled"], false);
    // The token is never shown again.
    assert!(!String::from_utf8_lossy(&r.body).contains(&decoded.secret));
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/agents", r#"{"name":"srv01"}"#, c, t),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/agents/srv01/rekey", "{}", c, t),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_ne!(r.json()["token"].as_str().unwrap(), token);
    let r = send(&f.app, json_req("DELETE", "/api/v1/agents/srv01", "", c, t)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(&f.app, get("/api/v1/agents", c)).await;
    assert_eq!(r.json().as_array().unwrap().len(), 0);
}

// --- Web terminal (§24) ---------------------------------------------------------------

mod terminal {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use daemun_core::api::AdminResult;
    use daemun_server::terminal::{
        OpenFuture, PtySize, Target, TargetInfo, TermInput, TermIo, TermOutput, Terminals,
    };
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpStream;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

    use super::*;

    type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

    /// A terminal that echoes input, reports its size, and exits with 3 on `exit\r`.
    #[derive(Default)]
    struct Echo {
        opened: Mutex<Vec<(String, String)>>,
        /// Set when the web side dropped the input, i.e. ended the processes.
        ended: Arc<AtomicBool>,
    }

    impl Terminals for Echo {
        fn targets(&self) -> Vec<TargetInfo> {
            vec![
                TargetInfo {
                    id: "server".into(),
                    kind: "server",
                    name: None,
                },
                TargetInfo {
                    id: "agent:srv01".into(),
                    kind: "agent",
                    name: Some("srv01".into()),
                },
            ]
        }

        fn open<'a>(&'a self, target: &'a Target, size: PtySize, by: &'a str) -> OpenFuture<'a> {
            Box::pin(async move {
                self.opened
                    .lock()
                    .unwrap()
                    .push((target.id().to_string(), by.to_string()));
                let (in_tx, mut in_rx) = mpsc::channel::<TermInput>(16);
                let (out_tx, out_rx) = mpsc::channel::<TermOutput>(16);
                let ended = self.ended.clone();
                tokio::spawn(async move {
                    let say = |s: PtySize| {
                        TermOutput::Data(format!("size {}x{}", s.cols, s.rows).into_bytes())
                    };
                    let _ = out_tx.send(say(size)).await;
                    while let Some(i) = in_rx.recv().await {
                        let out = match i {
                            TermInput::Data(d) if d == b"exit\r" => TermOutput::Exit(Some(3)),
                            TermInput::Data(d) => TermOutput::Data(d),
                            TermInput::Resize(s) => say(s),
                        };
                        let exit = matches!(out, TermOutput::Exit(_));
                        let _ = out_tx.send(out).await;
                        if exit {
                            return;
                        }
                    }
                    ended.store(true, Ordering::SeqCst);
                });
                AdminResult::Ok(TermIo {
                    input: in_tx,
                    output: out_rx,
                })
            })
        }
    }

    struct Live {
        f: Fixture,
        echo: Arc<Echo>,
        addr: SocketAddr,
    }

    async fn live(idle: Duration, check: Duration) -> Live {
        let echo = Arc::new(Echo::default());
        let terminals: Arc<dyn Terminals> = echo.clone();
        let f = fixture_with(true, move |s| {
            s.terminals = terminals;
            s.terminal_idle = idle;
            s.terminal_check = check;
        })
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = f.app.clone();
        let cancel = f.cancel.clone();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
            .unwrap();
        });
        Live { f, echo, addr }
    }

    fn grant(f: &Fixture, on: bool) {
        let path = f.data.admins_file();
        let mut db = AdminDb::load(&path).unwrap();
        db.set_terminal("root", on).unwrap();
        db.save(&path).unwrap();
    }

    /// Opens a terminal; `Err` is the HTTP status the upgrade was refused with.
    async fn connect(
        l: &Live,
        query: &str,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> Result<Ws, u16> {
        let mut req = format!("ws://{}/api/v1/terminal{query}", l.addr)
            .into_client_request()
            .unwrap();
        if let Some(c) = cookie {
            req.headers_mut().insert("cookie", c.parse().unwrap());
        }
        if let Some(o) = origin {
            req.headers_mut().insert("origin", o.parse().unwrap());
        }
        match connect_async(req).await {
            Ok((ws, _)) => Ok(ws),
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
            Err(e) => panic!("websocket failed: {e}"),
        }
    }

    fn own_origin(l: &Live) -> String {
        format!("http://{}", l.addr)
    }

    async fn next_text(ws: &mut Ws) -> String {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("no message in time")
                .expect("socket ended")
                .unwrap();
            match msg {
                Message::Binary(b) => return String::from_utf8(b.to_vec()).unwrap(),
                Message::Close(c) => panic!("closed early: {c:?}"),
                _ => {}
            }
        }
    }

    /// Reads until the close frame; returns its code and reason.
    async fn close_of(ws: &mut Ws) -> (u16, String) {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("not closed in time");
            match msg {
                Some(Ok(Message::Close(Some(c)))) => return (c.code.into(), c.reason.to_string()),
                Some(Ok(Message::Close(None))) | None => return (0, String::new()),
                Some(Ok(_)) => {}
                Some(Err(e)) => panic!("socket error: {e}"),
            }
        }
    }

    #[tokio::test]
    async fn terminal_refuses_other_origins_and_missing_cookies() {
        let l = live(Duration::from_secs(60), Duration::from_secs(60)).await;
        grant(&l.f, true);
        let (cookie, _) = login(&l.f.app).await;
        let mine = own_origin(&l);

        assert_eq!(connect(&l, "", None, Some(&mine)).await.err(), Some(401));
        for bad in [
            "http://evil.example",
            "http://localhost:1",
            "https://127.0.0.1",
            "null",
        ] {
            assert_eq!(
                connect(&l, "", Some(&cookie), Some(bad)).await.err(),
                Some(403),
                "{bad}"
            );
        }
        assert_eq!(connect(&l, "", Some(&cookie), None).await.err(), Some(403));
        assert!(l.echo.opened.lock().unwrap().is_empty(), "nothing started");

        let mut ws = connect(&l, "", Some(&cookie), Some(&mine)).await.unwrap();
        assert_eq!(next_text(&mut ws).await, "size 80x24");
        l.f.cancel.cancel();
    }

    #[tokio::test]
    async fn terminal_needs_the_admins_terminal_right() {
        let l = live(Duration::from_secs(60), Duration::from_secs(60)).await;
        let (cookie, _) = login(&l.f.app).await;
        let mine = own_origin(&l);
        assert_eq!(
            connect(&l, "", Some(&cookie), Some(&mine)).await.err(),
            Some(403)
        );
        let r = send(&l.f.app, get("/api/v1/terminal/targets", Some(&cookie))).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert!(l.echo.opened.lock().unwrap().is_empty());

        grant(&l.f, true);
        let r = send(&l.f.app, get("/api/v1/auth/session", Some(&cookie))).await;
        assert_eq!(r.json()["terminal"], true);
        let r = send(&l.f.app, get("/api/v1/terminal/targets", Some(&cookie))).await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.json()[0]["id"], "server");
        assert_eq!(r.json()[1]["id"], "agent:srv01");
        assert_eq!(r.json()[1]["kind"], "agent");
        assert_eq!(r.json()[1]["name"], "srv01");
        assert_eq!(
            connect(&l, "?target=srv01", Some(&cookie), Some(&mine))
                .await
                .err(),
            Some(404)
        );
        assert!(connect(&l, "", Some(&cookie), Some(&mine)).await.is_ok());
        // An agent target reaches `open` with the agent's id (the audit names it too).
        let mut ws = connect(&l, "?target=agent:srv01", Some(&cookie), Some(&mine))
            .await
            .unwrap();
        assert_eq!(next_text(&mut ws).await, "size 80x24");
        assert_eq!(
            l.echo.opened.lock().unwrap().last().unwrap(),
            &("agent:srv01".to_string(), "root".to_string())
        );
        l.f.cancel.cancel();
    }

    #[tokio::test]
    async fn terminal_relays_input_output_resize_and_exit() {
        let l = live(Duration::from_secs(60), Duration::from_secs(60)).await;
        grant(&l.f, true);
        let (cookie, _) = login(&l.f.app).await;
        let mut ws = connect(
            &l,
            "?target=server&cols=100&rows=30",
            Some(&cookie),
            Some(&own_origin(&l)),
        )
        .await
        .unwrap();
        assert_eq!(next_text(&mut ws).await, "size 100x30");
        ws.send(Message::Binary(b"dir\r".to_vec().into()))
            .await
            .unwrap();
        assert_eq!(next_text(&mut ws).await, "dir\r");
        ws.send(Message::Text(
            r#"{"type":"resize","cols":120,"rows":40}"#.into(),
        ))
        .await
        .unwrap();
        assert_eq!(next_text(&mut ws).await, "size 120x40");
        ws.send(Message::Binary(b"exit\r".to_vec().into()))
            .await
            .unwrap();
        assert_eq!(close_of(&mut ws).await, (1000, "exit 3".into()));
        assert_eq!(
            *l.echo.opened.lock().unwrap(),
            vec![("server".to_string(), "root".to_string())]
        );
        l.f.cancel.cancel();
    }

    #[tokio::test]
    async fn terminal_closes_when_idle() {
        let l = live(Duration::from_millis(400), Duration::from_secs(60)).await;
        grant(&l.f, true);
        let (cookie, _) = login(&l.f.app).await;
        let mut ws = connect(&l, "", Some(&cookie), Some(&own_origin(&l)))
            .await
            .unwrap();
        // Output alone does not count as activity; input does.
        assert_eq!(next_text(&mut ws).await, "size 80x24");
        tokio::time::sleep(Duration::from_millis(250)).await;
        ws.send(Message::Binary(b"x".to_vec().into()))
            .await
            .unwrap();
        assert_eq!(next_text(&mut ws).await, "x");
        let t = std::time::Instant::now();
        assert_eq!(close_of(&mut ws).await.0, 4001);
        assert!(
            t.elapsed() >= Duration::from_millis(250),
            "input reset the idle timer"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(l.echo.ended.load(Ordering::SeqCst), "processes ended");
        l.f.cancel.cancel();
    }

    #[tokio::test]
    async fn terminal_closes_when_the_right_is_removed_or_on_logout() {
        let l = live(Duration::from_secs(60), Duration::from_millis(50)).await;
        grant(&l.f, true);
        let (cookie, csrf) = login(&l.f.app).await;
        let mine = own_origin(&l);

        let mut ws = connect(&l, "", Some(&cookie), Some(&mine)).await.unwrap();
        assert_eq!(next_text(&mut ws).await, "size 80x24");
        grant(&l.f, false);
        assert_eq!(close_of(&mut ws).await.0, 4003);

        grant(&l.f, true);
        let mut ws = connect(&l, "", Some(&cookie), Some(&mine)).await.unwrap();
        assert_eq!(next_text(&mut ws).await, "size 80x24");
        let r = send(
            &l.f.app,
            json_req(
                "POST",
                "/api/v1/auth/logout",
                "",
                Some(&cookie),
                Some(&csrf),
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT);
        assert_eq!(close_of(&mut ws).await.0, 4003);
        l.f.cancel.cancel();
    }
}

/// One request on a connection of its own; returns the status line and headers, and the body.
async fn over_tcp(
    port: u16,
    method: &str,
    path: &str,
    extra: &str,
    body: &str,
) -> (String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n{body}",
        body.len()
    );
    tcp.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let _ = tcp.read_to_end(&mut buf).await;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    (head.to_string(), body.to_string())
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_console_moves_without_a_restart() {
    let f = fixture(true).await;
    let mut db = AdminDb::load(&f.data.admins_file()).unwrap();
    db.set_terminal("root", true).unwrap();
    db.save(&f.data.admins_file()).unwrap();
    let admin = AdminService::start(StartOptions {
        dir: f.data.clone(),
        port: Some(0),
        run_mode: RunMode::Foreground,
    })
    .await
    .unwrap();
    let (first, second) = (free_port(), free_port());
    let cancel = CancellationToken::new();
    let cfg = WebConfig {
        listen: format!("127.0.0.1:{first}"),
        ..WebConfig::default()
    };
    let console = tokio::spawn(crate::serve(admin.clone(), cfg, cancel.clone()));
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", first))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let creds = format!(r#"{{"name":"root","password":"{PASSWORD}"}}"#);
    let (head, body) = over_tcp(first, "POST", "/api/v1/auth/login", "", &creds).await;
    let cookie = head
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|c| c.split(';').next())
        .unwrap()
        .to_string();
    let csrf = serde_json::from_str::<Value>(&body).unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let auth = format!("Cookie: {cookie}\r\nX-Daemun-CSRF: {csrf}\r\n");
    let put = async |port: u16, listen: String, tls: Option<(&str, &str)>| {
        let body = serde_json::json!({
            "listen": listen,
            "tls_cert": tls.map(|t| t.0),
            "tls_key": tls.map(|t| t.1),
            "allow_http": listen.starts_with("192.0.2."),
        });
        over_tcp(port, "PUT", "/api/v1/web", &auth, &body.to_string()).await
    };
    let saved = || Config::load(&f.data).unwrap().web;

    // Refusals leave the console where it is: a taken port, the network without TLS or
    // consent, the SFTP port, a certificate that is not there.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let missing = f.data.path().join("none.pem");
    let missing = missing.to_str().unwrap();
    for (listen, tls, reason) in [
        (taken.local_addr().unwrap().to_string(), None, "port_in_use"),
        (format!("0.0.0.0:{second}"), None, "web_needs_tls"),
        (
            format!("127.0.0.1:{}", admin.status().port),
            None,
            "web_port_is_sftp",
        ),
        (
            format!("127.0.0.1:{first}"),
            Some((missing, missing)),
            "web_tls_files",
        ),
        (
            format!("127.0.0.1:{first}"),
            Some(("c.pem", "k.pem")),
            "web_tls_files",
        ),
        // Same port, so the old listener has already closed when this one fails.
        (format!("192.0.2.1:{first}"), None, "web_address_missing"),
    ] {
        let (_, body) = put(first, listen.clone(), tls).await;
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["reason"], reason, "{listen}: {body}");
    }
    assert_eq!(saved().listen, WebConfig::default().listen);

    // Another port: the login goes along, and the old port closes.
    let (head, _) = put(first, format!("127.0.0.1:{second}"), None).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(saved().listen, format!("127.0.0.1:{second}"));
    let (head, _) = over_tcp(second, "GET", "/api/v1/status", &auth, "").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", first))
            .await
            .is_err()
    );

    // The same port, from HTTP to HTTPS, with a live feed open: it ends, HTTP goes.
    let feed_auth = auth.clone();
    let feed =
        tokio::spawn(
            async move { over_tcp(second, "GET", "/api/v1/events", &feed_auth, "").await },
        );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (c, k) = (f.data.path().join("c.pem"), f.data.path().join("k.pem"));
    std::fs::write(&c, cert.cert.pem()).unwrap();
    std::fs::write(&k, cert.signing_key.serialize_pem()).unwrap();
    let files = Some((c.to_str().unwrap(), k.to_str().unwrap()));
    let (head, body) = put(second, format!("127.0.0.1:{second}"), files).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head} {body}");
    assert_eq!(saved().tls_cert.as_deref(), Some(c.as_path()));
    tokio::time::timeout(Duration::from_secs(5), feed)
        .await
        .expect("the live feed ends")
        .unwrap();
    let (head, _) = over_tcp(second, "GET", "/api/v1/status", &auth, "").await;
    assert!(
        !head.starts_with("HTTP/1.1"),
        "plain HTTP still answered: {head}"
    );

    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), console)
        .await
        .expect("the console stops")
        .unwrap()
        .unwrap();
    f.cancel.cancel();
}

#[tokio::test]
async fn moving_the_console_takes_a_server_administrator() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let body = r#"{"listen":"0.0.0.0:8022","tls_cert":null,"tls_key":null,"allow_http":true}"#;
    let r = send(
        &f.app,
        json_req("PUT", "/api/v1/web", body, Some(&cookie), Some(&csrf)),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["params"]["what"], "web_access");
    f.cancel.cancel();
}

fn make_server_admin(f: &Fixture, name: &str, server: bool, terminal: bool) {
    let path = f.data.admins_file();
    let mut db = AdminDb::load(&path).unwrap();
    db.set_rights(name, Some(server), Some(terminal)).unwrap();
    db.save(&path).unwrap();
}

#[tokio::test]
async fn the_first_administrator_needs_the_setup_code() {
    let f = fixture(false).await;
    let setup = |code: &str, pw: &str| {
        let body = serde_json::json!({ "code": code, "name": "boss", "password": pw }).to_string();
        json_req("POST", "/api/v1/auth/setup", &body, None, None)
    };
    // No code was made yet, so nothing matches.
    let r = send(&f.app, setup("AAAA-AAAA-AAAA-AAAA", PASSWORD)).await;
    assert_eq!(r.json()["reason"], "setup_code_wrong");
    let code = daemun_core::setup::issue(&f.data).unwrap();
    let r = send(&f.app, setup("AAAA-AAAA-AAAA-AAAA", PASSWORD)).await;
    assert_eq!(r.json()["reason"], "setup_code_wrong");
    // A refused password does not use the code up.
    let r = send(&f.app, setup(&code, "short")).await;
    assert_eq!(r.json()["reason"], "password_too_short");
    let r = send(&f.app, setup(&code, PASSWORD)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.headers.contains_key(header::SET_COOKIE));
    assert_eq!(r.json()["admin"], "boss");
    assert_eq!(r.json()["server"], true);
    assert_eq!(r.json()["terminal"], false, "no terminal by default");
    // Once only, and never next to an administrator.
    let r = send(&f.app, setup(&code, PASSWORD)).await;
    assert_eq!(r.json()["reason"], "admins_exist");
    assert!(!f.data.setup_file().exists());
}

#[tokio::test]
async fn guessing_the_setup_code_locks_out() {
    let f = fixture(false).await;
    let code = daemun_core::setup::issue(&f.data).unwrap();
    let body = |code: &str| {
        serde_json::json!({ "code": code, "name": "boss", "password": PASSWORD }).to_string()
    };
    let wrong = body("AAAA-AAAA-AAAA-AAAA");
    for _ in 0..5 {
        send(
            &f.app,
            json_req("POST", "/api/v1/auth/setup", &wrong, None, None),
        )
        .await;
    }
    let right = body(&code);
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/auth/setup", &right, None, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(AdminDb::load(&f.data.admins_file()).unwrap().is_empty());
}

#[tokio::test]
async fn administrators_are_managed_with_the_password_again() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let (c, t) = (Some(cookie.as_str()), Some(csrf.as_str()));
    let new = |confirm: &str| {
        serde_json::json!({
            "name": "eve", "password": "long-enough-pw", "server": false, "terminal": false,
            "confirm": confirm,
        })
        .to_string()
    };
    let r = send(&f.app, get("/api/v1/admins", c)).await;
    assert_eq!(r.json()["reason"], "needs_server_right");
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/admins", &new(PASSWORD), c, t),
    )
    .await;
    assert_eq!(r.json()["reason"], "needs_server_right");

    make_server_admin(&f, "root", true, false);
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/admins", &new("guess"), c, t),
    )
    .await;
    assert_eq!(r.json()["reason"], "wrong_password");
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/admins", &new(PASSWORD), c, t),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = send(
        &f.app,
        json_req("POST", "/api/v1/admins", &new(PASSWORD), c, t),
    )
    .await;
    assert_eq!(r.json()["reason"], "admin_exists");

    // Right passwords do not add up to a lockout.
    for on in [true, false, true, false, true, false, true] {
        let body = serde_json::json!({ "server": on, "confirm": PASSWORD }).to_string();
        let r = send(&f.app, json_req("PATCH", "/api/v1/admins/eve", &body, c, t)).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT);
    }
    let list = send(&f.app, get("/api/v1/admins", c)).await.json();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("argon2"), "no hashes");

    // Nobody shuts themselves out.
    let body = serde_json::json!({ "server": false, "confirm": PASSWORD }).to_string();
    let r = send(
        &f.app,
        json_req("PATCH", "/api/v1/admins/root", &body, c, t),
    )
    .await;
    assert_eq!(r.json()["reason"], "own_rights");
    let body = serde_json::json!({ "confirm": PASSWORD }).to_string();
    let r = send(
        &f.app,
        json_req("DELETE", "/api/v1/admins/ROOT", &body, c, t),
    )
    .await;
    assert_eq!(r.json()["reason"], "own_rights");
    let r = send(
        &f.app,
        json_req("DELETE", "/api/v1/admins/eve", &body, c, t),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn ones_own_password_changes_and_starts_a_new_session() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let (c, t) = (Some(cookie.as_str()), Some(csrf.as_str()));
    let body = |current: &str, new: &str| {
        serde_json::json!({ "current": current, "password": new }).to_string()
    };
    let path = "/api/v1/auth/password";
    let r = send(
        &f.app,
        json_req("POST", path, &body("guess", "another-good-1"), c, t),
    )
    .await;
    assert_eq!(r.json()["reason"], "wrong_password");
    let r = send(
        &f.app,
        json_req("POST", path, &body(PASSWORD, "aaaaaaaaaaaa"), c, t),
    )
    .await;
    assert_eq!(r.json()["reason"], "password_too_simple");
    let r = send(
        &f.app,
        json_req("POST", path, &body(PASSWORD, "another-good-1"), c, t),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let set = r.headers[header::SET_COOKIE].to_str().unwrap().to_string();
    let r = send(&f.app, get("/api/v1/status", c)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "the old session ended");
    let r = send(&f.app, get("/api/v1/status", set.split(';').next())).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn the_web_terminal_is_off_until_turned_on() {
    assert!(!WebConfig::default().terminal);
    let f = fixture(true).await;
    make_server_admin(&f, "root", true, true);
    let (cookie, csrf) = login(&f.app).await;
    let (c, t) = (Some(cookie.as_str()), Some(csrf.as_str()));
    let set = |on: bool, confirm: &str| {
        let body = serde_json::json!({ "on": on, "confirm": confirm }).to_string();
        json_req("PUT", "/api/v1/web/terminal", &body, c, t)
    };
    assert_eq!(send(&f.app, set(false, PASSWORD)).await.json()["on"], false);
    let r = send(&f.app, get("/api/v1/auth/session", c)).await;
    assert_eq!(r.json()["terminal"], false, "the right alone is not enough");
    let r = send(&f.app, get("/api/v1/terminal/targets", c)).await;
    assert_eq!(r.json()["reason"], "web_terminal_off");
    assert_eq!(
        send(&f.app, set(true, "guess")).await.json()["reason"],
        "wrong_password"
    );
    assert_eq!(send(&f.app, set(true, PASSWORD)).await.json()["on"], true);
    assert!(Config::load(&f.data).unwrap().web.terminal, "saved");
    make_server_admin(&f, "root", false, false);
    let r = send(&f.app, set(false, PASSWORD)).await;
    assert_eq!(r.json()["reason"], "needs_server_right");
}

/// `manage` stays off in every accepted request: tests must not touch this computer's firewall.
#[tokio::test]
async fn the_firewall_cannot_shut_out_who_changes_it() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let put = |body: &str| {
        let mut req = json_req("PUT", "/api/v1/firewall", body, Some(&cookie), Some(&csrf));
        let peer: SocketAddr = "203.0.113.7:50000".parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(peer));
        req
    };
    let r = send(&f.app, put(r#"{"remote":"10.0.0.0/8"}"#)).await;
    assert_eq!(r.json()["reason"], "needs_server_right");
    make_server_admin(&f, "root", true, false);
    let r = send(&f.app, put(r#"{"manage":true,"remote":"10.0.0.0/8"}"#)).await;
    assert_eq!(r.json()["reason"], "firewall_shuts_you_out");
    assert_eq!(r.json()["params"]["peer"], "203.0.113.7");
    let r = send(&f.app, put(r#"{"remote":"not an address"}"#)).await;
    assert_eq!(r.json()["reason"], "firewall_remote");
    // Unmanaged, the list is only kept for later.
    let r = send(&f.app, put(r#"{"remote":"10.0.0.0/8, 192.168.0.5"}"#)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["firewall_remote"], "10.0.0.0/8,192.168.0.5");
    assert_eq!(
        Config::load(&f.data).unwrap().firewall.remote,
        "10.0.0.0/8,192.168.0.5"
    );
}

#[tokio::test]
async fn updating_agents_takes_a_server_administrator() {
    let f = fixture(true).await;
    let (cookie, csrf) = login(&f.app).await;
    let body = r#"{"names":[],"exe":"C:\\x\\daemun-agent.exe","sha256":null}"#;
    let send_it = || {
        json_req(
            "POST",
            "/api/v1/agent-update",
            body,
            Some(&cookie),
            Some(&csrf),
        )
    };
    let r = send(&f.app, send_it()).await;
    assert_eq!(r.json()["reason"], "needs_server_right");
    make_server_admin(&f, "root", true, false);
    let r = send(&f.app, send_it()).await;
    assert_ne!(r.status, StatusCode::FORBIDDEN);
    assert!(!r.status.is_success(), "no such file, no agents");
}

/// Before 0.2.0 admins.toml had only `terminal`. Giving that up keeps the server right, so the
/// last server administrator does not shut themselves out.
#[tokio::test]
async fn an_older_administrator_gives_up_the_terminal_and_stays() {
    let f = fixture(true).await;
    let path = f.data.admins_file();
    let old = std::fs::read_to_string(&path).unwrap() + "terminal = true\n";
    std::fs::write(&path, old).unwrap();
    let (cookie, csrf) = login(&f.app).await;
    let (c, t) = (Some(cookie.as_str()), Some(csrf.as_str()));
    let body = serde_json::json!({ "terminal": false, "confirm": PASSWORD }).to_string();
    let r = send(
        &f.app,
        json_req("PATCH", "/api/v1/admins/root", &body, c, t),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = send(&f.app, get("/api/v1/admins", c)).await;
    assert_eq!(r.json()[0]["server"], true);
    assert_eq!(r.json()[0]["terminal"], false);
}
