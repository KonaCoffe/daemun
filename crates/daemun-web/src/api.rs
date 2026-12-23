//! `/api/v1`: thin adapters over `AdminService` (docs/DESIGN.md §12.2).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Instant;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, FromRequest, Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Extension, Json, Router, middleware};
use daemun_core::api::{
    AdminError, AdminPatch, AuditQuery, FirewallPatch, FirewallState, LogKind, LogStorage,
    NewAdmin, NewShare, NewUser, PruneResult, SharePatch, Status, UserPatch,
};
use daemun_core::config::{RetentionConfig, WebConfig, check_remote, remote_allows};
use daemun_core::reason::{Privilege, Reason};
use daemun_core::shares::ShareKind;
use daemun_core::users::Mount;
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;

use crate::AppState;
use crate::auth::{self, AdminName};

/// What the API answers with when it fails: an `AdminError` as serialized (`{code, message}`),
/// or one of the web's own codes in the same shape.
#[derive(Debug)]
pub enum ApiError {
    Admin(AdminError),
    Unauthorized(String),
    TooManyAttempts,
}

impl ApiError {
    pub fn unauthorized() -> Self {
        ApiError::Unauthorized("log in first".into())
    }
}

impl From<AdminError> for ApiError {
    fn from(e: AdminError) -> Self {
        ApiError::Admin(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            ApiError::Admin(e) => {
                let status = match &e {
                    AdminError::NotFound(_) => StatusCode::NOT_FOUND,
                    AdminError::Conflict(_) => StatusCode::CONFLICT,
                    AdminError::Invalid(_) => StatusCode::BAD_REQUEST,
                    AdminError::Forbidden(_) => StatusCode::FORBIDDEN,
                    AdminError::NotImplemented(_) => StatusCode::NOT_IMPLEMENTED,
                    AdminError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
                };
                if status.is_server_error() {
                    tracing::warn!(error = %e, "web api request failed");
                }
                (status, serde_json::to_value(&e).unwrap_or_default())
            }
            ApiError::Unauthorized(m) => (
                StatusCode::UNAUTHORIZED,
                json!({"code": "unauthorized", "message": m}),
            ),
            ApiError::TooManyAttempts => (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"code": "too_many_attempts", "message": "too many failed logins; try again in 10 minutes"}),
            ),
        };
        (status, Json(body)).into_response()
    }
}

/// `Json` whose rejections come back as `invalid` in our error shape.
pub struct JsonBody<T>(pub T);

impl<T, S> FromRequest<S> for JsonBody<T>
where
    Json<T>: FromRequest<S, Rejection = JsonRejection>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(v)| JsonBody(v))
            .map_err(|e| {
                ApiError::from(AdminError::from(Reason::BadRequest {
                    detail: e.body_text(),
                }))
            })
    }
}

type ApiResult<T> = Result<T, ApiError>;

pub fn routes(state: AppState) -> Router {
    let protected = Router::new()
        .route("/auth/logout", post(auth::logout))
        .route("/status", get(status))
        .route("/port", put(change_port))
        .route("/firewall", put(set_firewall))
        .route("/firewall/sync", post(sync_firewall))
        .route("/admins", get(list_admins).post(add_admin))
        .route("/admins/{name}", patch(update_admin).delete(remove_admin))
        .route("/auth/password", post(auth::change_password))
        .route("/gate", put(set_gate))
        .route("/users", get(list_users).post(add_user))
        .route("/users/{name}", patch(update_user).delete(remove_user))
        .route("/users/{name}/mounts", put(set_user_mounts))
        .route("/mounts/import", post(import_mounts))
        .route("/mounts/export", get(export_mounts))
        .route("/shares", get(list_shares).post(add_share))
        .route("/shares/{name}", patch(update_share).delete(remove_share))
        .route("/shares/{name}/test", post(test_share))
        .route("/shares/{name}/trust", post(trust_share))
        .route("/shares/{name}/reconnect", post(reconnect_share))
        .route("/quota/rescan", post(quota_rescan))
        .route("/agents", get(list_agents).post(add_agent))
        .route("/agents/{name}", delete(remove_agent))
        .route("/agents/{name}/rekey", post(rekey_agent))
        .route("/agent-update", post(update_agents))
        .route("/sessions", get(list_sessions))
        .route("/sessions/{id}", delete(kick_session))
        .route("/audit", get(query_audit))
        .route("/events", get(events))
        .route("/logs/stream", get(log_stream))
        .route("/logs/level", get(log_level).put(set_log_level))
        .route("/logs/storage", get(log_storage))
        .route("/logs/retention", get(get_retention).put(set_retention))
        .route("/logs/prune", post(prune_logs))
        .route("/web", get(get_web).put(set_web))
        .route("/web/terminal", get(get_terminal).put(set_terminal))
        .route("/terminal", get(crate::terminal::open))
        .route("/terminal/targets", get(crate::terminal::targets))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_admin,
        ));
    Router::new()
        .route("/auth/session", get(auth::session))
        .route("/auth/login", post(auth::login))
        .route("/auth/setup", post(auth::setup))
        .merge(protected)
        .fallback(not_found)
        .layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        ))
        .with_state(state)
}

async fn not_found() -> ApiError {
    AdminError::from(Reason::ApiNotFound).into()
}

async fn status(State(s): State<AppState>) -> Json<Status> {
    Json(s.admin.status())
}

#[derive(Deserialize)]
struct PortChange {
    port: u16,
    #[serde(default = "yes")]
    firewall: bool,
}

fn yes() -> bool {
    true
}

/// Runs the whole change; the steps stream over `/events` as they happen.
async fn change_port(
    State(s): State<AppState>,
    Extension(AdminName(by)): Extension<AdminName>,
    JsonBody(req): JsonBody<PortChange>,
) -> ApiResult<Json<Status>> {
    if req.port == 0 {
        return Err(AdminError::from(Reason::PortOutOfRange).into());
    }
    tracing::info!(admin = %by, port = req.port, "web console: port change");
    s.admin.change_port(req.port, req.firewall).await?;
    Ok(Json(s.admin.status()))
}

async fn sync_firewall(State(s): State<AppState>) -> ApiResult<Json<FirewallState>> {
    Ok(Json(s.admin.sync_firewall().await?))
}

/// Who may connect at all, so it takes a server administrator. A rule that would shut out
/// the browser asking for it is refused: nobody could take it back from here.
async fn set_firewall(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    JsonBody(patch): JsonBody<FirewallPatch>,
) -> ApiResult<Json<Status>> {
    server_admin(&s, &admin, Privilege::Firewall)?;
    let current = s.admin.config().firewall;
    if patch.manage.unwrap_or(current.manage) {
        let remote = match &patch.remote {
            Some(r) => check_remote(r).map_err(AdminError::from)?,
            None => current.remote,
        };
        if remote_allows(&remote, peer.ip()) == Some(false) {
            let peer = peer.ip().to_canonical().to_string();
            return Err(AdminError::from(Reason::FirewallShutsYouOut { peer }).into());
        }
    }
    s.admin.set_firewall(patch).await?;
    Ok(Json(s.admin.status()))
}

async fn list_admins(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
) -> ApiResult<impl IntoResponse> {
    server_admin(&s, &admin, Privilege::Administrators)?;
    Ok(Json(s.admin.list_admins()?))
}

/// A change to administrators, with the password of whoever makes it.
#[derive(Deserialize)]
struct Confirmed<T> {
    confirm: String,
    #[serde(flatten)]
    change: T,
}

async fn add_admin(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    JsonBody(b): JsonBody<Confirmed<NewAdmin>>,
) -> ApiResult<StatusCode> {
    server_admin(&s, &admin, Privilege::Administrators)?;
    auth::confirm(&s, &admin, peer.ip(), b.confirm).await?;
    s.admin.add_admin(b.change).await?;
    Ok(StatusCode::CREATED)
}

async fn update_admin(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(name): Path<String>,
    JsonBody(b): JsonBody<Confirmed<AdminPatch>>,
) -> ApiResult<StatusCode> {
    server_admin(&s, &admin, Privilege::Administrators)?;
    let own = name.eq_ignore_ascii_case(&admin);
    // Someone else has to do it, so the console never loses its last server administrator.
    if own && b.change.server == Some(false) {
        return Err(AdminError::from(Reason::OwnRights).into());
    }
    auth::confirm(&s, &admin, peer.ip(), b.confirm).await?;
    s.admin.update_admin(&name, b.change).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Nothing {}

async fn remove_admin(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(name): Path<String>,
    JsonBody(b): JsonBody<Confirmed<Nothing>>,
) -> ApiResult<StatusCode> {
    server_admin(&s, &admin, Privilege::Administrators)?;
    if name.eq_ignore_ascii_case(&admin) {
        return Err(AdminError::from(Reason::OwnRights).into());
    }
    let Nothing {} = b.change;
    auth::confirm(&s, &admin, peer.ip(), b.confirm).await?;
    s.admin.remove_admin(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, Deserialize)]
struct Switch {
    on: bool,
}

async fn get_terminal(State(s): State<AppState>) -> Json<Switch> {
    Json(Switch {
        on: crate::terminal::turned_on(&s),
    })
}

/// Turns the web terminal on or off. On needs the password too: it opens a way to a shell
/// as the service account.
async fn set_terminal(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    JsonBody(b): JsonBody<Confirmed<Switch>>,
) -> ApiResult<Json<Switch>> {
    server_admin(&s, &admin, Privilege::WebTerminal)?;
    auth::confirm(&s, &admin, peer.ip(), b.confirm).await?;
    s.admin.set_web_terminal(b.change.on).await?;
    Ok(get_terminal(State(s)).await)
}

#[derive(Deserialize)]
struct Gate {
    open: bool,
}

async fn set_gate(
    State(s): State<AppState>,
    JsonBody(req): JsonBody<Gate>,
) -> ApiResult<Json<Status>> {
    s.admin.set_gate(req.open).await?;
    Ok(Json(s.admin.status()))
}

async fn list_users(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.admin.list_users())
}

/// Rights that reach as far as the service account (LocalSystem): a folder of the server's
/// choosing as a home or share, a shell, `ssh -J` to agents. Only a server administrator may
/// hand them out (§12.4).
fn server_admin(s: &AppState, admin: &str, what: Privilege) -> ApiResult<()> {
    let admins = s.admins.load().map_err(AdminError::from)?;
    if admins.get(admin).is_some_and(|a| a.is_server_admin()) {
        Ok(())
    } else {
        Err(AdminError::from(Reason::NeedsServerRight { what }).into())
    }
}

async fn add_user(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    JsonBody(user): JsonBody<NewUser>,
) -> ApiResult<StatusCode> {
    server_admin(&s, &admin, Privilege::HomeFolder)?;
    s.admin.add_user(user).await?;
    Ok(StatusCode::CREATED)
}

async fn update_user(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    Path(name): Path<String>,
    JsonBody(patch): JsonBody<UserPatch>,
) -> ApiResult<StatusCode> {
    if patch.home.is_some() {
        server_admin(&s, &admin, Privilege::HomeFolder)?;
    }
    if patch.shell == Some(true) {
        server_admin(&s, &admin, Privilege::Shell)?;
    }
    if patch.agents.as_ref().is_some_and(|a| !a.is_empty()) {
        server_admin(&s, &admin, Privilege::Agents)?;
    }
    // Setting a way into, or turning on, an account that already has such rights would hand
    // them to whoever sets it.
    let wide = s
        .admin
        .list_users()
        .into_iter()
        .any(|u| u.name.eq_ignore_ascii_case(&name) && (u.shell || !u.agents.is_empty()));
    if wide
        && (patch.password.is_some()
            || patch.keys.is_some()
            || patch.key_only.is_some()
            || patch.enabled == Some(true))
    {
        server_admin(&s, &admin, Privilege::WideAccount)?;
    }
    s.admin.update_user(&name, patch).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_user(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult<StatusCode> {
    s.admin.remove_user(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_user_mounts(
    State(s): State<AppState>,
    Path(name): Path<String>,
    JsonBody(mounts): JsonBody<Vec<Mount>>,
) -> ApiResult<StatusCode> {
    s.admin.set_user_mounts(&name, mounts).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ImportParams {
    #[serde(default)]
    mode: daemun_core::mountcsv::ImportMode,
    #[serde(default)]
    dry_run: bool,
}

/// The body is the CSV file as uploaded; its encoding is worked out here (§23).
async fn import_mounts(
    State(s): State<AppState>,
    query: Result<Query<ImportParams>, axum::extract::rejection::QueryRejection>,
    body: axum::body::Bytes,
) -> ApiResult<impl IntoResponse> {
    let Query(p) = query.map_err(|e| {
        AdminError::from(Reason::BadRequest {
            detail: e.body_text(),
        })
    })?;
    let (csv, encoding) = daemun_core::mountcsv::decode(&body);
    let report = s
        .admin
        .import_mounts(daemun_core::api::MountImport {
            csv,
            encoding: encoding.to_string(),
            mode: p.mode,
            dry_run: p.dry_run,
        })
        .await?;
    Ok(Json(report))
}

#[derive(Deserialize)]
struct ExportParams {
    user: Option<String>,
}

async fn export_mounts(
    State(s): State<AppState>,
    Query(p): Query<ExportParams>,
) -> ApiResult<impl IntoResponse> {
    let user = p.user.filter(|u| !u.is_empty());
    let csv = s.admin.export_mounts(user.as_deref())?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"daemun-mounts.csv\"",
            ),
        ],
        csv,
    ))
}

async fn list_shares(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.admin.list_shares())
}

async fn add_share(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    JsonBody(share): JsonBody<NewShare>,
) -> ApiResult<StatusCode> {
    if matches!(share.kind, ShareKind::Local { .. }) {
        server_admin(&s, &admin, Privilege::ShareFolder)?;
    }
    s.admin.add_share(share).await?;
    Ok(StatusCode::CREATED)
}

async fn update_share(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    Path(name): Path<String>,
    JsonBody(patch): JsonBody<SharePatch>,
) -> ApiResult<StatusCode> {
    if matches!(patch.kind, Some(ShareKind::Local { .. })) {
        server_admin(&s, &admin, Privilege::ShareFolder)?;
    }
    s.admin.update_share(&name, patch).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Force {
    #[serde(default)]
    force: bool,
}

async fn remove_share(
    State(s): State<AppState>,
    Path(name): Path<String>,
    query: Result<Query<Force>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<StatusCode> {
    let Query(f) = query.map_err(|e| {
        AdminError::from(Reason::BadRequest {
            detail: e.body_text(),
        })
    })?;
    s.admin.remove_share(&name, f.force).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn test_share(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.admin.test_share(&name).await?))
}

async fn list_agents(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.admin.list_agents())
}

#[derive(Deserialize)]
struct NewAgent {
    name: String,
    #[serde(default)]
    address: Option<String>,
}

async fn add_agent(
    State(s): State<AppState>,
    JsonBody(a): JsonBody<NewAgent>,
) -> ApiResult<impl IntoResponse> {
    let token = s.admin.add_agent(&a.name, a.address).await?;
    Ok((StatusCode::CREATED, Json(token)))
}

#[derive(Deserialize, Default)]
struct Rekey {
    #[serde(default)]
    address: Option<String>,
}

async fn rekey_agent(
    State(s): State<AppState>,
    Path(name): Path<String>,
    JsonBody(r): JsonBody<Rekey>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.admin.rekey_agent(&name, r.address).await?))
}

async fn remove_agent(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<StatusCode> {
    s.admin.remove_agent(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AgentsUpdate {
    /// None for every enrolled agent.
    #[serde(default)]
    names: Vec<String>,
    /// The new daemun-agent.exe, a path on this server.
    exe: std::path::PathBuf,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    allow_downgrade: bool,
}

/// Puts a program of this server on the agents' servers, run as their service account.
async fn update_agents(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    JsonBody(u): JsonBody<AgentsUpdate>,
) -> ApiResult<impl IntoResponse> {
    server_admin(&s, &admin, Privilege::AgentUpdate)?;
    let sha256 = u.sha256.filter(|h| !h.trim().is_empty());
    let done = s
        .admin
        .update_agents(u.names, &u.exe, sha256, u.allow_downgrade)
        .await?;
    Ok(Json(done))
}

#[derive(Deserialize)]
struct Trust {
    host_key: String,
}

async fn trust_share(
    State(s): State<AppState>,
    Path(name): Path<String>,
    JsonBody(t): JsonBody<Trust>,
) -> ApiResult<StatusCode> {
    s.admin.trust_share(&name, &t.host_key).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reconnect_share(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.admin.reconnect_share(&name).await?))
}

async fn quota_rescan(State(s): State<AppState>) -> StatusCode {
    s.admin.quota_rescan();
    StatusCode::ACCEPTED
}

async fn list_sessions(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.admin.list_sessions())
}

async fn kick_session(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let id: u64 = id
        .parse()
        .map_err(|_| AdminError::from(Reason::InvalidSessionId { id: id.clone() }))?;
    s.admin.kick_session(id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `?from=&to=` are Unix seconds, as in §12.2.
#[derive(Deserialize)]
struct AuditParams {
    from: Option<u64>,
    to: Option<u64>,
    user: Option<String>,
    action: Option<String>,
    #[serde(default)]
    limit: usize,
}

async fn query_audit(
    State(s): State<AppState>,
    query: Result<Query<AuditParams>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<impl IntoResponse> {
    let Query(p) = query.map_err(|e| {
        AdminError::from(Reason::BadRequest {
            detail: e.body_text(),
        })
    })?;
    let blank = |v: Option<String>| v.filter(|s| !s.is_empty());
    let q = AuditQuery {
        from_unix: p.from,
        to_unix: p.to,
        user: blank(p.user),
        action: blank(p.action),
        limit: p.limit,
    };
    Ok(Json(s.admin.query_audit(&q).await?))
}

/// When a stream ends: at shutdown, when the session expires, or once the session is no
/// longer good (logout, the admin removed or given a new password), checked as often as an
/// open terminal checks its right.
async fn stream_end(s: AppState, token: String, expires: Instant) {
    let mut check = tokio::time::interval(s.terminal_check);
    loop {
        tokio::select! {
            _ = s.cancel.cancelled() => return,
            _ = tokio::time::sleep_until(expires.into()) => return,
            _ = check.tick() => {
                if !matches!(auth::live_session(&s, &token), Ok(Some(_))) {
                    return;
                }
            }
        }
    }
}

/// Every `Event` as one JSON `data:` line. A `resync` event means some were dropped
/// (the reader lagged) and the page should refetch. Ends with [`stream_end`].
async fn events(
    State(s): State<AppState>,
    Extension(expires): Extension<Instant>,
    Extension(auth::SessionToken(token)): Extension<auth::SessionToken>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let end = stream_end(s.clone(), token, expires);
    let stream = BroadcastStream::new(s.admin.subscribe())
        .map(|item| {
            Ok(match item {
                Ok(event) => SseEvent::default()
                    .json_data(&event)
                    .unwrap_or_else(|_| SseEvent::default().event("resync").data("{}")),
                Err(BroadcastStreamRecvError::Lagged(_)) => {
                    SseEvent::default().event("resync").data("{}")
                }
            })
        })
        .take_until(Box::pin(end));
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// `GET /logs/stream?level=&share=&user=&agent=&text=`: the lines kept so far, then each new
/// one, as SSE (§21). When this reader falls behind, a `skipped` event says how many lines
/// it missed; the stream goes on.
async fn log_stream(
    State(s): State<AppState>,
    Extension(expires): Extension<Instant>,
    Extension(auth::SessionToken(token)): Extension<auth::SessionToken>,
    query: Result<Query<daemun_core::api::LogFilter>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>> {
    let Query(filter) = query.map_err(|e| {
        AdminError::from(Reason::BadRequest {
            detail: e.body_text(),
        })
    })?;
    let hub = daemun_server::livelog::hub();
    // Subscribed first, so no line falls between the backlog and the live part.
    let rx = hub.subscribe();
    let backlog = hub.since(0, &filter, daemun_server::livelog::RING);
    let last = backlog.last().map_or(0, |l| l.seq);
    let line = |l: &daemun_core::api::LogLine| {
        SseEvent::default()
            .json_data(l)
            .unwrap_or_else(|_| SseEvent::default().event("skipped").data("1"))
    };
    let end = stream_end(s.clone(), token, expires);
    let first: Vec<Result<SseEvent, Infallible>> = backlog.iter().map(|l| Ok(line(l))).collect();
    let live = BroadcastStream::new(rx).filter_map(move |item| {
        let filter = filter.clone();
        async move {
            match item {
                Ok(l) if l.seq > last && daemun_server::livelog::matches(&l, &filter) => {
                    Some(Ok(line(&l)))
                }
                Ok(_) => None,
                Err(BroadcastStreamRecvError::Lagged(n)) => {
                    Some(Ok(SseEvent::default().event("skipped").data(n.to_string())))
                }
            }
        }
    });
    let stream = futures_util::stream::iter(first)
        .chain(live)
        .take_until(Box::pin(end));
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn log_storage(State(s): State<AppState>) -> ApiResult<Json<LogStorage>> {
    Ok(Json(s.admin.log_storage()?))
}

#[derive(Deserialize)]
struct Prune {
    kind: LogKind,
    keep_days: u32,
}

/// Removing audit records hides what was done, so it takes a server administrator.
async fn prune_logs(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    JsonBody(b): JsonBody<Prune>,
) -> ApiResult<Json<PruneResult>> {
    if b.kind == LogKind::Audit {
        server_admin(&s, &admin, Privilege::AuditPrune)?;
    }
    Ok(Json(s.admin.prune_logs(b.kind, b.keep_days, &admin)?))
}

async fn get_retention(State(s): State<AppState>) -> Json<RetentionConfig> {
    Json(s.admin.retention())
}

/// Shorter keeping removes audit records, so this takes a server administrator too.
async fn set_retention(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    JsonBody(r): JsonBody<RetentionConfig>,
) -> ApiResult<Json<RetentionConfig>> {
    server_admin(&s, &admin, Privilege::Retention)?;
    Ok(Json(s.admin.set_retention(r, &admin).await?))
}

/// How the console is reached: the part of `[web]` it can change itself (§12.4).
#[derive(Serialize, Deserialize)]
struct WebAccess {
    listen: String,
    tls_cert: Option<std::path::PathBuf>,
    tls_key: Option<std::path::PathBuf>,
    allow_http: bool,
}

impl From<WebConfig> for WebAccess {
    fn from(c: WebConfig) -> Self {
        Self {
            listen: c.listen,
            tls_cert: c.tls_cert,
            tls_key: c.tls_key,
            allow_http: c.allow_http,
        }
    }
}

async fn get_web(State(s): State<AppState>) -> Json<WebAccess> {
    Json(s.admin.config().web.into())
}

/// Moves the console, and answers over the old connection. It names files of the server and
/// can open the console to the network, so it takes a server administrator.
async fn set_web(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    JsonBody(w): JsonBody<WebAccess>,
) -> ApiResult<Json<WebAccess>> {
    server_admin(&s, &admin, Privilege::WebAccess)?;
    let cfg = WebConfig {
        listen: w.listen.trim().to_string(),
        tls_cert: w.tls_cert,
        tls_key: w.tls_key,
        allow_http: w.allow_http,
        ..s.admin.config().web
    };
    s.shared.change(cfg, admin).await?;
    Ok(Json(s.admin.config().web.into()))
}

async fn log_level() -> impl IntoResponse {
    Json(daemun_server::livelog::hub().level())
}

#[derive(Deserialize)]
struct SetLevel {
    /// `remote=debug`, or "default" (or nothing) to go back to the starting level.
    #[serde(default)]
    spec: Option<String>,
    #[serde(default)]
    minutes: Option<u64>,
}

async fn set_log_level(JsonBody(b): JsonBody<SetLevel>) -> ApiResult<impl IntoResponse> {
    let info = daemun_server::livelog::hub()
        .set_level(
            b.spec.as_deref(),
            b.minutes.map(|m| std::time::Duration::from_secs(m * 60)),
        )
        .map_err(|m| AdminError::Invalid(m.into()))?;
    Ok(Json(info))
}
