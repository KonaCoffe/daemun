//! Web console terminal over a WebSocket (docs/DESIGN.md §24).
//!
//! A WebSocket upgrade cannot carry the CSRF header, so the upgrade is let through only
//! with the session cookie (SameSite=Strict) **and** an `Origin` equal to the console's own.
//!
//! Frames: binary from the browser is keyboard input, text is a JSON control message
//! (`{"type":"resize","cols":..,"rows":..}`); binary to the browser is terminal output. The
//! close code says why the terminal ended (see [`End`]).

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::Extension;
use axum::Json;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, Uri, header};
use axum::response::{IntoResponse, Response};
use daemun_core::api::AdminError;
use daemun_server::terminal::{PtySize, Target, TargetInfo, TermInput, TermOutput};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::AppState;
use crate::api::ApiError;
use crate::auth::{AdminName, SessionToken};
use daemun_core::reason::Reason;

/// No keyboard input for this long closes the terminal.
pub const IDLE: Duration = Duration::from_secs(15 * 60);
/// How often an open terminal checks that its session and right still hold.
pub const CHECK: Duration = Duration::from_secs(5);
/// Largest frame from the browser (a big paste).
const MAX_MESSAGE: usize = 1 << 20;

/// Close codes the SPA explains to the admin.
pub mod close {
    pub const EXITED: u16 = 1000;
    pub const SHUTDOWN: u16 = 1001;
    pub const IDLE: u16 = 4001;
    pub const REVOKED: u16 = 4003;
    pub const FAILED: u16 = 4011;
}

#[derive(Deserialize)]
pub struct OpenQuery {
    #[serde(default = "server")]
    target: String,
    cols: Option<u16>,
    rows: Option<u16>,
}

fn server() -> String {
    "server".into()
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols: u32::from(cols.clamp(2, 1000)),
        rows: u32::from(rows.clamp(2, 1000)),
    }
}

/// True when `Origin` names exactly this console: same scheme, host and port as the
/// request was sent to. A page on another origin (or with none) cannot open a terminal
/// even if the browser attaches the cookie.
fn same_origin(headers: &HeaderMap, uri: &Uri, secure: bool) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()));
    let Some(host) = host else { return false };
    let scheme = if secure { "https" } else { "http" };
    origin.eq_ignore_ascii_case(&format!("{scheme}://{host}"))
}

/// Whether `admin` may (still) use a terminal on the session `token`.
fn allowed(s: &AppState, admin: &str, token: Option<&str>) -> Result<bool, ApiError> {
    if let Some(t) = token
        && crate::auth::live_session(s, t)?.is_none()
    {
        return Ok(false);
    }
    let admins = s.admins.load().map_err(AdminError::from)?;
    Ok(turned_on(s) && admins.get(admin).is_some_and(|a| a.terminal))
}

/// `[web].terminal`: off unless someone turned it on.
pub(crate) fn turned_on(s: &AppState) -> bool {
    s.admin.config().web.terminal
}

pub async fn targets(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
) -> Result<Json<Vec<TargetInfo>>, ApiError> {
    if !allowed(&s, &admin, None)? {
        return Err(refusal(&s).into());
    }
    Ok(Json(s.terminals.targets()))
}

fn refusal(s: &AppState) -> AdminError {
    if turned_on(s) {
        Reason::TerminalNotAllowed.into()
    } else {
        Reason::WebTerminalOff.into()
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn open(
    State(s): State<AppState>,
    Extension(AdminName(admin)): Extension<AdminName>,
    Extension(SessionToken(token)): Extension<SessionToken>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<OpenQuery>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    if !same_origin(&headers, &uri, s.secure) {
        tracing::warn!(target: "audit", op = "web-terminal-denied", user = %admin, peer = %peer.ip(), path = "foreign origin");
        return Err(AdminError::from(Reason::TerminalCrossOrigin).into());
    }
    if !allowed(&s, &admin, Some(&token))? {
        tracing::warn!(target: "audit", op = "web-terminal-denied", user = %admin, peer = %peer.ip(), path = %q.target);
        return Err(refusal(&s).into());
    }
    let target = Target::parse(&q.target).ok_or_else(|| {
        AdminError::from(Reason::TerminalTargetNotFound {
            target: q.target.clone(),
        })
    })?;
    // An agent keeps one set of rights per name, shared by every session under it: a shell
    // opened under an admin's name would reach an account of that name logged in there too.
    if matches!(target, Target::Agent(_))
        && s.admin
            .list_users()
            .iter()
            .any(|u| u.name.eq_ignore_ascii_case(&admin))
    {
        tracing::warn!(target: "audit", op = "web-terminal-denied", user = %admin, peer = %peer.ip(), path = %format!("{} (an account has this name)", q.target));
        return Err(AdminError::from(Reason::AdminNameIsAccount {
            admin: admin.clone(),
        })
        .into());
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return Ok(e.into_response()),
    };
    let size = size(q.cols.unwrap_or(80), q.rows.unwrap_or(24));
    Ok(ws
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| relay(socket, s, admin, token, target, size, peer))
        .into_response())
}

/// Why a terminal ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Exited(Option<u32>),
    /// The browser closed or went away.
    Closed,
    Idle,
    /// Logged out, admin removed, the right taken away, or web terminals turned off.
    Revoked,
    Shutdown,
    Failed,
}

impl End {
    fn audit(self) -> String {
        match self {
            End::Exited(Some(c)) => format!("exit {c}"),
            End::Exited(None) => "exit".into(),
            End::Closed => "closed".into(),
            End::Idle => "idle".into(),
            End::Revoked => "revoked".into(),
            End::Shutdown => "shutdown".into(),
            End::Failed => "failed".into(),
        }
    }

    fn close_frame(self) -> Option<CloseFrame> {
        let (code, reason) = match self {
            End::Exited(_) => (close::EXITED, self.audit()),
            End::Closed => return None,
            End::Idle => (close::IDLE, "no input for too long".into()),
            End::Revoked => (
                close::REVOKED,
                "session ended or terminal right removed".into(),
            ),
            End::Shutdown => (close::SHUTDOWN, "server stopping".into()),
            End::Failed => (close::FAILED, "cannot start the terminal".into()),
        };
        Some(CloseFrame {
            code,
            reason: reason.into(),
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Control {
    Resize { cols: u16, rows: u16 },
}

async fn relay(
    socket: WebSocket,
    s: AppState,
    admin: String,
    token: String,
    target: Target,
    size: PtySize,
    peer: SocketAddr,
) {
    let started = Instant::now();
    let peer = peer.ip();
    tracing::info!(target: "audit", op = "web-terminal", user = %admin, peer = %peer, path = %target.id());
    let (mut sink, mut stream) = socket.split();

    let end = match s.terminals.open(&target, size, &admin).await {
        Err(e) => {
            tracing::warn!(user = %admin, target = %target.id(), error = %e, "web terminal not started");
            let _ = sink
                .send(Message::Binary(
                    format!("daemun: {e}\r\n").into_bytes().into(),
                ))
                .await;
            End::Failed
        }
        Ok(io) => {
            let input = io.input;
            let mut output = io.output;
            let mut last_input = Instant::now();
            let mut check = tokio::time::interval(s.terminal_check);
            check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let idle_at = tokio::time::Instant::from_std(last_input + s.terminal_idle);
                tokio::select! {
                    out = output.recv() => match out {
                        Some(TermOutput::Data(d)) => {
                            if sink.send(Message::Binary(d.into())).await.is_err() {
                                break End::Closed;
                            }
                        }
                        Some(TermOutput::Exit(code)) => break End::Exited(code),
                        None => break End::Exited(None),
                    },
                    msg = stream.next() => match msg {
                        Some(Ok(Message::Binary(b))) => {
                            last_input = Instant::now();
                            if input.send(TermInput::Data(b.to_vec())).await.is_err() {
                                break End::Exited(None);
                            }
                        }
                        Some(Ok(Message::Text(t))) => {
                            if let Ok(Control::Resize { cols, rows }) = serde_json::from_str(&t) {
                                last_input = Instant::now();
                                let _ = input.send(TermInput::Resize(self::size(cols, rows))).await;
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break End::Closed,
                        Some(Ok(_)) => {}
                    },
                    _ = tokio::time::sleep_until(idle_at) => break End::Idle,
                    _ = check.tick() => {
                        if !allowed(&s, &admin, Some(&token)).unwrap_or(false) {
                            break End::Revoked;
                        }
                    }
                    _ = s.cancel.cancelled() => break End::Shutdown,
                }
            }
            // `input` drops here, which ends every process in the terminal.
        }
    };

    if let Some(frame) = end.close_frame() {
        let _ = sink.send(Message::Close(Some(frame))).await;
    }
    let _ = sink.close().await;
    let secs = started.elapsed().as_secs();
    tracing::info!(target: "audit", op = "web-terminal-end", user = %admin, peer = %peer,
        path = %format!("{} {secs}s {}", target.id(), end.audit()));
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn origin_must_match_scheme_host_and_port() {
        let uri: Uri = "/api/v1/terminal".parse().unwrap();
        let h = |origin: Option<&str>, host: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::HOST, host.parse().unwrap());
            if let Some(o) = origin {
                m.insert(header::ORIGIN, o.parse().unwrap());
            }
            m
        };
        assert!(same_origin(
            &h(Some("http://127.0.0.1:8022"), "127.0.0.1:8022"),
            &uri,
            false
        ));
        assert!(same_origin(
            &h(Some("https://srv:8443"), "srv:8443"),
            &uri,
            true
        ));
        assert!(!same_origin(&h(None, "127.0.0.1:8022"), &uri, false));
        assert!(!same_origin(
            &h(Some("http://evil.example"), "127.0.0.1:8022"),
            &uri,
            false
        ));
        assert!(!same_origin(
            &h(Some("http://127.0.0.1:9999"), "127.0.0.1:8022"),
            &uri,
            false
        ));
        assert!(!same_origin(
            &h(Some("https://127.0.0.1:8022"), "127.0.0.1:8022"),
            &uri,
            false
        ));
        assert!(!same_origin(
            &h(Some("http://srv:8443"), "srv:8443"),
            &uri,
            true
        ));
        assert!(!same_origin(
            &h(Some("null"), "127.0.0.1:8022"),
            &uri,
            false
        ));
    }
}
