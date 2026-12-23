//! Admin login, in-memory sessions, CSRF and the login lockout (docs/DESIGN.md §12.4).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use cookie::{Cookie, SameSite};
use daemun_core::admins::{Admin, AdminDb};
use daemun_core::api::{AdminError, AdminPatch};
use daemun_core::users::{validate_name, validate_password};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::api::{ApiError, JsonBody};
use daemun_core::reason::Reason;

/// The session cookie over plain HTTP and over TLS. Two names, because a browser that still
/// holds a `Secure` cookie does not let an HTTP page replace it: after a switch from HTTPS
/// to HTTP on the same host, nobody could log in.
const COOKIE: &str = "daemun_session";
const COOKIE_TLS: &str = "daemun_session_tls";

fn cookie_name(state: &AppState) -> &'static str {
    if state.secure { COOKIE_TLS } else { COOKIE }
}
pub const CSRF_HEADER: &str = "x-daemun-csrf";

/// Failures from one address before it is locked out, and for how long.
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(10 * 60);

/// Modified time and length of admins.toml when it was last read.
type Stamp = Option<(SystemTime, u64)>;

/// admins.toml, reread whenever it changes on disk so `daemun admin add|del` takes effect
/// without a restart.
pub struct AdminStore {
    path: PathBuf,
    cache: Mutex<Option<(Stamp, Arc<AdminDb>)>>,
}

impl AdminStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cache: Mutex::new(None),
        }
    }

    pub fn load(&self) -> anyhow::Result<Arc<AdminDb>> {
        let stamp = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let mut cache = self.cache.lock().expect("admin cache poisoned");
        if let Some((cached, db)) = cache.as_ref()
            && *cached == stamp
        {
            return Ok(db.clone());
        }
        let db = Arc::new(AdminDb::load(&self.path)?);
        *cache = Some((stamp, db.clone()));
        Ok(db)
    }
}

#[derive(Clone)]
pub struct Session {
    pub admin: String,
    pub csrf: String,
    pub expires: Instant,
    /// The admin's password hash at login: a new password ends the sessions made with the
    /// old one, which is the point of changing it after a leak.
    hash: String,
}

#[derive(Default)]
pub struct Sessions(Mutex<HashMap<String, Session>>);

impl Sessions {
    fn create(&self, admin: String, hash: String, ttl: Duration) -> (String, Session) {
        let session = Session {
            admin,
            csrf: random_token(),
            expires: Instant::now() + ttl,
            hash,
        };
        let token = random_token();
        let mut map = self.0.lock().expect("sessions poisoned");
        let now = Instant::now();
        map.retain(|_, s| s.expires > now);
        map.insert(token.clone(), session.clone());
        (token, session)
    }

    pub(crate) fn get(&self, token: &str) -> Option<Session> {
        let mut map = self.0.lock().expect("sessions poisoned");
        match map.get(token) {
            Some(s) if s.expires > Instant::now() => Some(s.clone()),
            Some(_) => {
                map.remove(token);
                None
            }
            None => None,
        }
    }

    fn remove(&self, token: &str) {
        self.0.lock().expect("sessions poisoned").remove(token);
    }
}

/// The session behind `token`, if it is live and its admin still exists with the password
/// it logged in with; a session that fails this is forgotten. With the admin's entry.
pub(crate) fn live_session(
    state: &AppState,
    token: &str,
) -> Result<Option<(Session, Admin)>, ApiError> {
    let Some(session) = state.sessions.get(token) else {
        return Ok(None);
    };
    let admins = state.admins.load().map_err(AdminError::from)?;
    match admins.get(&session.admin) {
        Some(a) if same(&a.hash, &session.hash) => Ok(Some((session, a.clone()))),
        _ => {
            state.sessions.remove(token);
            Ok(None)
        }
    }
}

#[derive(Default)]
pub struct LoginLimiter(Mutex<HashMap<IpAddr, (u32, Instant)>>);

impl LoginLimiter {
    /// Counts an attempt before the password is checked, so parallel guesses cannot all slip
    /// past the limit. False when the address is locked out.
    fn try_attempt(&self, ip: IpAddr) -> bool {
        let mut map = self.0.lock().expect("limiter poisoned");
        map.retain(|_, (_, since)| since.elapsed() < LOCKOUT);
        let entry = map.entry(ip).or_insert((0, Instant::now()));
        if entry.0 >= MAX_FAILURES {
            return false;
        }
        entry.0 += 1;
        true
    }

    fn clear(&self, ip: IpAddr) {
        self.0.lock().expect("limiter poisoned").remove(&ip);
    }
}

/// 256 random bits, hex.
fn random_token() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn cookie_token(state: &AppState, headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(Cookie::split_parse)
        .filter_map(Result::ok)
        .find(|c| c.name() == cookie_name(state))
        .map(|c| c.value().to_string())
}

fn set_cookie(state: &AppState, value: String, max_age: Duration) -> String {
    Cookie::build((cookie_name(state), value))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Strict)
        .secure(state.secure)
        .max_age(cookie::time::Duration::seconds(max_age.as_secs() as i64))
        .build()
        .to_string()
}

/// The admin a request is made by; set by [`require_admin`].
#[derive(Clone)]
pub struct AdminName(pub String);

/// The session token a request came with; set by [`require_admin`]. Long-lived requests
/// (the terminal) use it to notice a logout.
#[derive(Clone)]
pub struct SessionToken(pub String);

/// Current session, if any. Lets the SPA recover its CSRF token after a reload and tells it
/// whether any admin exists yet.
#[derive(Serialize)]
pub struct SessionState {
    pub admins_exist: bool,
    pub admin: Option<String>,
    pub csrf: Option<String>,
    /// Whether this admin is a server administrator (§12.4).
    pub server: bool,
    /// Whether this admin may open the web terminal now (§24): the right, and the switch.
    pub terminal: bool,
}

impl SessionState {
    fn of(state: &AppState, admin: &Admin, csrf: String) -> Self {
        Self {
            admins_exist: true,
            admin: Some(admin.name.clone()),
            csrf: Some(csrf),
            server: admin.is_server_admin(),
            terminal: admin.terminal && crate::terminal::turned_on(state),
        }
    }
}

pub async fn session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SessionState>, ApiError> {
    let admins = state.admins.load().map_err(AdminError::from)?;
    let current = match cookie_token(&state, &headers) {
        Some(t) => live_session(&state, &t)?,
        None => None,
    };
    Ok(Json(match current {
        Some((s, a)) => SessionState::of(&state, &a, s.csrf),
        None => SessionState {
            admins_exist: !admins.is_empty(),
            admin: None,
            csrf: None,
            server: false,
            terminal: false,
        },
    }))
}

#[derive(Deserialize)]
pub struct Login {
    pub name: String,
    pub password: String,
}

pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    JsonBody(body): JsonBody<Login>,
) -> Result<Response, ApiError> {
    let ip = peer.ip();
    if !state.limiter.try_attempt(ip) {
        return Err(ApiError::TooManyAttempts);
    }
    let name = body.name.clone();
    let Some(admin) = verify(&state, body.name, body.password).await? else {
        tracing::warn!(target: "audit", op = "web-login-failed", user = %daemun_core::users::log_name(&name), peer = %ip, path = "");
        tokio::time::sleep(state.fail_delay).await;
        return Err(ApiError::Unauthorized("wrong name or password".into()));
    };
    state.limiter.clear(ip);
    tracing::info!(target: "audit", op = "web-login", user = %admin.name, peer = %ip, path = "");
    Ok(start_session(&state, &admin))
}

/// The administrator, if the password is right.
async fn verify(
    state: &AppState,
    name: String,
    password: String,
) -> Result<Option<Admin>, ApiError> {
    let admins = state.admins.load().map_err(AdminError::from)?;
    // Given back when the hash is done: a failed login's delay must not hold a slot others
    // wait for.
    let _permit = state
        .hasher
        .acquire()
        .await
        .map_err(|e| AdminError::Internal(e.to_string().into()))?;
    tokio::task::spawn_blocking(move || admins.verify(&name, &password).cloned())
        .await
        .map_err(|e| AdminError::Internal(e.to_string().into()).into())
}

/// Logs `admin` in: the answer sets the cookie and carries the CSRF token.
fn start_session(state: &AppState, admin: &Admin) -> Response {
    let (token, session) = state
        .sessions
        .create(admin.name.clone(), admin.hash.clone(), state.ttl);
    (
        [(header::SET_COOKIE, set_cookie(state, token, state.ttl))],
        Json(SessionState::of(state, admin, session.csrf)),
    )
        .into_response()
}

fn entry(state: &AppState, name: &str) -> Result<Admin, ApiError> {
    let admins = state.admins.load().map_err(AdminError::from)?;
    admins
        .get(name)
        .cloned()
        .ok_or_else(|| AdminError::from(Reason::AdminNotFound { name: name.into() }).into())
}

#[derive(Deserialize)]
pub struct Setup {
    pub code: String,
    pub name: String,
    pub password: String,
}

/// Makes the first administrator with the code of `daemun admin setup-code`, and logs them
/// in. Guesses count as failed logins.
pub async fn setup(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    JsonBody(body): JsonBody<Setup>,
) -> Result<Response, ApiError> {
    let ip = peer.ip();
    let name = body.name.trim();
    // Says nothing about the code, so a refused password is not a guess.
    validate_name(name).map_err(AdminError::invalid)?;
    validate_password(name, &body.password).map_err(AdminError::invalid)?;
    if !state.limiter.try_attempt(ip) {
        return Err(ApiError::TooManyAttempts);
    }
    let made = state
        .admin
        .first_admin(&body.code, name, &body.password)
        .await;
    if let Err(e) = made {
        tracing::warn!(target: "audit", op = "web-setup-failed", user = %name, peer = %ip, path = "");
        tokio::time::sleep(state.fail_delay).await;
        return Err(e.into());
    }
    state.limiter.clear(ip);
    tracing::info!(target: "audit", op = "web-setup", user = %name, peer = %ip, path = "");
    Ok(start_session(&state, &entry(&state, name)?))
}

/// Checks the password of the administrator making a request, for changes a stolen session
/// must not be enough for. Wrong ones count towards the lockout.
pub(crate) async fn confirm(
    state: &AppState,
    admin: &str,
    ip: IpAddr,
    password: String,
) -> Result<(), ApiError> {
    if !state.limiter.try_attempt(ip) {
        return Err(ApiError::TooManyAttempts);
    }
    if verify(state, admin.to_string(), password).await?.is_none() {
        tracing::warn!(target: "audit", op = "web-confirm-failed", user = %admin, peer = %ip, path = "");
        tokio::time::sleep(state.fail_delay).await;
        return Err(AdminError::from(Reason::WrongPassword).into());
    }
    state.limiter.clear(ip);
    Ok(())
}

#[derive(Deserialize)]
pub struct OwnPassword {
    pub current: String,
    pub password: String,
}

/// Any administrator's own password. Ends their sessions, this one too, and starts a new one.
pub async fn change_password(
    State(state): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    JsonBody(body): JsonBody<OwnPassword>,
) -> Result<Response, ApiError> {
    confirm(&state, &admin, peer.ip(), body.current).await?;
    let patch = AdminPatch {
        password: Some(body.password),
        ..Default::default()
    };
    state.admin.update_admin(&admin, patch).await?;
    Ok(start_session(&state, &entry(&state, &admin)?))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_token(&state, &headers) {
        state.sessions.remove(&token);
    }
    (
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            set_cookie(&state, String::new(), Duration::ZERO),
        )],
    )
        .into_response()
}

/// Lets a request through only with a live session of an admin who still exists, and, for
/// anything that changes state, the session's CSRF token in `X-Daemun-CSRF`.
pub async fn require_admin(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let token = cookie_token(&state, req.headers()).ok_or(ApiError::unauthorized())?;
    let (session, _) = live_session(&state, &token)?.ok_or(ApiError::unauthorized())?;
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe {
        let sent = req
            .headers()
            .get(CSRF_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !same(sent, &session.csrf) {
            return Err(AdminError::from(Reason::CsrfMismatch).into());
        }
    }
    let who = session.admin.clone();
    req.extensions_mut().insert(AdminName(session.admin));
    req.extensions_mut().insert(SessionToken(token));
    req.extensions_mut().insert(session.expires);
    Ok(daemun_server::audit::acting(who, next.run(req)).await)
}
