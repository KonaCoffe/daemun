//! Web console: `/api/v1`, SSE and the embedded SPA (docs/DESIGN.md §12). M5 owns this crate.

mod api;
mod assets;
mod auth;
pub mod i18n;
mod terminal;
mod tls;

#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::http::{HeaderName, HeaderValue, header};
use daemun_core::api::{AdminError, AdminResult};
use daemun_core::config::WebConfig;
use daemun_core::reason::Reason;
use daemun_server::admin::AdminService;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tower_http::set_header::SetResponseHeaderLayer;

use daemun_server::terminal::{LocalTerminals, Terminals};

use crate::auth::{AdminStore, LoginLimiter, Sessions};

/// No inline scripts or styles, no framing, nothing from other origins.
const CSP: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; \
                   frame-ancestors 'none'; form-action 'self'";

/// Wait after a failed login, so guessing stays slow even below the lockout.
const LOGIN_FAIL_DELAY: Duration = Duration::from_secs(1);

pub(crate) struct Inner {
    pub admin: Arc<AdminService>,
    pub admins: AdminStore,
    pub sessions: Arc<Sessions>,
    pub limiter: Arc<LoginLimiter>,
    pub shared: Shared,
    /// Bounds concurrent Argon2 checks, like the SSH side's `[auth].hash_concurrency`.
    pub hasher: tokio::sync::Semaphore,
    /// Cookies get `Secure` when the console runs over TLS.
    pub secure: bool,
    pub ttl: Duration,
    pub fail_delay: Duration,
    pub cancel: CancellationToken,
    /// Where web terminals open (§24).
    pub terminals: Arc<dyn Terminals>,
    /// A terminal with no input for this long is closed.
    pub terminal_idle: Duration,
    /// How often an open terminal rechecks the session and the admin's right.
    pub terminal_check: Duration,
    /// Listening on loopback: requests must name a loopback host (see [`loopback_host`]).
    pub loopback: bool,
    /// Console languages: built-in packs and `<data folder>/i18n/*.json` (§26).
    pub i18n: i18n::Packs,
}

pub(crate) type AppState = Arc<Inner>;

/// Serves the console until `cancel` fires. Returns at once when the console is disabled.
pub async fn serve(
    admin: Arc<AdminService>,
    cfg: WebConfig,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    if !cfg.enabled {
        return Ok(());
    }
    // run.rs only reports our error at shutdown, so say it now as well.
    let result = run(admin, cfg, cancel).await;
    if let Err(e) = &result {
        tracing::error!(error = %format!("{e:#}"), "web console not started");
    }
    result
}

/// What outlives a change of address: logins, the lockout, and the way to ask for a change.
#[derive(Clone)]
pub(crate) struct Shared {
    pub sessions: Arc<Sessions>,
    pub limiter: Arc<LoginLimiter>,
    changes: mpsc::Sender<Change>,
}

/// A new `[web]`, asked for by the admin `by`.
struct Change {
    cfg: WebConfig,
    by: String,
    reply: oneshot::Sender<AdminResult<()>>,
}

impl Shared {
    fn new() -> (Self, mpsc::Receiver<Change>) {
        let (changes, rx) = mpsc::channel(1);
        let shared = Self {
            sessions: Arc::default(),
            limiter: Arc::default(),
            changes,
        };
        (shared, rx)
    }

    /// Serves the console as `cfg` says from now on, or leaves it as it was and says why.
    pub async fn change(&self, cfg: WebConfig, by: String) -> AdminResult<()> {
        let gone = || AdminError::Internal("the web console is stopping".into());
        let (reply, done) = oneshot::channel();
        self.changes
            .send(Change { cfg, by, reply })
            .await
            .map_err(|_| gone())?;
        done.await.map_err(|_| gone())?
    }
}

/// A checked `[web]`: where to listen, and the certificate when there is one.
#[derive(Clone)]
struct Plan {
    cfg: WebConfig,
    addr: SocketAddr,
    tls: Option<TlsAcceptor>,
}

impl Plan {
    fn new(cfg: WebConfig) -> anyhow::Result<Self> {
        let addr = check_listen(&cfg)?;
        let tls = match (&cfg.tls_cert, &cfg.tls_key) {
            (Some(cert), Some(key)) => {
                Some(tls::acceptor(cert, key).map_err(|e| Reason::WebTlsFiles {
                    detail: format!("{e:#}"),
                })?)
            }
            _ => None,
        };
        Ok(Self { cfg, addr, tls })
    }

    /// Binds the address. With `wait`, a listener that is just closing gets time to go.
    async fn bind(&self, wait: bool) -> std::io::Result<TcpListener> {
        use std::io::ErrorKind::{AddrInUse, PermissionDenied};
        let mut tries = if wait { 30 } else { 0 };
        loop {
            match TcpListener::bind(self.addr).await {
                Err(e) if tries > 0 && matches!(e.kind(), AddrInUse | PermissionDenied) => {
                    tries -= 1;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                r => return r,
            }
        }
    }
}

/// Runs the console and moves it when an admin changes how it is reached.
struct Console {
    admin: Arc<AdminService>,
    shared: Shared,
    cancel: CancellationToken,
    plan: Plan,
    /// Stops what serves now: its listener, live feeds and web terminals.
    current: CancellationToken,
    served: JoinSet<()>,
}

async fn run(
    admin: Arc<AdminService>,
    cfg: WebConfig,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    let plan = Plan::new(cfg)?;
    let listener = plan
        .bind(false)
        .await
        .with_context(|| format!("binding web console to {}", plan.addr))?;
    let (shared, mut changes) = Shared::new();
    let mut console = Console {
        admin,
        shared,
        current: cancel.child_token(),
        cancel: cancel.clone(),
        plan,
        served: JoinSet::new(),
    };
    console.serve(listener);
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(change) = changes.recv() => {
                let done = console.change(change.cfg, &change.by).await;
                let _ = change.reply.send(done);
            }
            // Finished ones only; the current one runs until it is cancelled.
            Some(_) = console.served.join_next() => {}
        }
    }
    while console.served.join_next().await.is_some() {}
    Ok(())
}

impl Console {
    /// Serves `self.plan` on `listener` until `self.current` is cancelled.
    fn serve(&mut self, listener: TcpListener) {
        self.current = self.cancel.child_token();
        let Plan { cfg, addr, tls } = self.plan.clone();
        let state = new_state(
            self.admin.clone(),
            &cfg,
            tls.is_some(),
            LOGIN_FAIL_DELAY,
            self.current.clone(),
            self.shared.clone(),
        );
        let app = router(state);
        tracing::info!(url = %format!("{}://{addr}/", cfg.scheme()), "web console listening");
        if tls.is_none() && !addr.ip().is_loopback() {
            tracing::warn!(
                "the web console is open to other computers over plain HTTP ([web].allow_http): \
                 passwords and session cookies can be read on the network"
            );
        }
        let stop = self.current.clone();
        self.served.spawn(async move {
            let served = match tls {
                Some(acceptor) => tls::serve(listener, acceptor, app, stop).await,
                None => axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
                .map_err(Into::into),
            };
            if let Err(e) = served {
                tracing::error!(error = %format!("{e:#}"), "web console stopped");
            }
        });
    }

    /// Listens as `cfg` says, saves it, and stops the old listener. The old one comes back
    /// when a step fails. The request that asked is answered over its open connection.
    async fn change(&mut self, cfg: WebConfig, by: &str) -> AdminResult<()> {
        for file in [&cfg.tls_cert, &cfg.tls_key].into_iter().flatten() {
            // A service starts in another folder than `daemun run`.
            if !file.is_absolute() {
                return Err(Reason::WebTlsFiles {
                    detail: format!("{} is not a full path", file.display()),
                }
                .into());
            }
        }
        let next = Plan::new(cfg)?;
        if next.addr.port() == 0 {
            return Err(Reason::PortOutOfRange.into());
        }
        self.admin.check_web_port(next.addr.port())?;

        // The same port cannot be bound twice, so there the old listener goes first.
        let same_port = next.addr.port() == self.plan.addr.port();
        if same_port {
            self.current.cancel();
        }
        let moved = async {
            let listener = next
                .bind(same_port)
                .await
                .map_err(|e| bind_error(&next, &e))?;
            self.admin.save_web(next.cfg.clone(), by).await?;
            Ok::<_, AdminError>(listener)
        }
        .await;
        match moved {
            Ok(listener) => {
                if next.tls.is_some() != self.plan.tls.is_some() {
                    // A session that crossed the network in the clear ends with HTTP.
                    self.shared.sessions = Arc::default();
                }
                let old = self.current.clone();
                self.plan = next;
                self.serve(listener);
                old.cancel();
                Ok(())
            }
            Err(e) => {
                if same_port {
                    match self.plan.bind(true).await {
                        Ok(listener) => self.serve(listener),
                        Err(e) => {
                            tracing::error!(error = %e, "web console could not go back to its old address; restart the server")
                        }
                    }
                }
                Err(e)
            }
        }
    }
}

fn bind_error(plan: &Plan, e: &std::io::Error) -> AdminError {
    let port = plan.addr.port();
    match e.kind() {
        std::io::ErrorKind::AddrInUse => Reason::PortInUse { port }.into(),
        std::io::ErrorKind::PermissionDenied => Reason::PortReserved { port }.into(),
        std::io::ErrorKind::AddrNotAvailable => Reason::WebAddressMissing {
            listen: plan.cfg.listen.clone(),
        }
        .into(),
        _ => AdminError::Internal(format!("binding web console to {}: {e}", plan.addr).into()),
    }
}

/// Loopback is the default; any other address needs both TLS files or `allow_http` (§12.4).
fn check_listen(cfg: &WebConfig) -> Result<SocketAddr, Reason> {
    let tls = match (&cfg.tls_cert, &cfg.tls_key) {
        (Some(_), Some(_)) => true,
        (None, None) => false,
        _ => return Err(Reason::WebTlsPair),
    };
    let listen = || cfg.listen.clone();
    let addr: SocketAddr = cfg
        .listen
        .parse()
        .map_err(|_| Reason::WebAddress { listen: listen() })?;
    if !addr.ip().is_loopback() && !tls && !cfg.allow_http {
        return Err(Reason::WebNeedsTls { listen: listen() });
    }
    Ok(addr)
}

pub(crate) fn new_state(
    admin: Arc<AdminService>,
    cfg: &WebConfig,
    secure: bool,
    fail_delay: Duration,
    cancel: CancellationToken,
    shared: Shared,
) -> AppState {
    let hasher = tokio::sync::Semaphore::new(admin.config().auth.effective_hash_concurrency());
    let terminals = Arc::new(LocalTerminals::new(
        admin.data_dir().path().to_path_buf(),
        admin.agents().clone(),
    ));
    let i18n = i18n::Packs::load(&admin.data_dir().path().join("i18n"));
    Arc::new(Inner {
        i18n,
        admins: AdminStore::new(admin.data_dir().admins_file()),
        admin,
        sessions: shared.sessions.clone(),
        limiter: shared.limiter.clone(),
        shared,
        hasher,
        secure,
        ttl: Duration::from_secs(cfg.session_ttl_secs.max(60)),
        fail_delay,
        cancel,
        terminals,
        terminal_idle: terminal::IDLE,
        terminal_check: terminal::CHECK,
        loopback: cfg
            .listen
            .parse::<SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback()),
    })
}

/// On loopback the console answers only to a loopback host name. A web page whose own name
/// the attacker points at 127.0.0.1 (DNS rebinding) otherwise talks to the console as a page
/// of the same origin; its requests still carry the attacker's name in `Host`. A request
/// without `Host` is no browser's and passes.
async fn loopback_host(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    let ok = !state.loopback
        || host.is_none_or(|h| {
            let name = match h.rsplit_once(':') {
                // `[::1]:8022`, `127.0.0.1:8022`, `localhost`
                Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
                _ => h,
            };
            matches!(
                name.to_ascii_lowercase().as_str(),
                "localhost" | "127.0.0.1" | "[::1]"
            )
        });
    if ok {
        next.run(req).await
    } else {
        (
            axum::http::StatusCode::MISDIRECTED_REQUEST,
            "this console answers only to localhost",
        )
            .into_response()
    }
}

pub(crate) fn router(state: AppState) -> Router {
    let header = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    Router::new()
        .nest("/api/v1", api::routes(state.clone()))
        .merge(i18n::routes().with_state(state.clone()))
        .fallback(assets::serve)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            loopback_host,
        ))
        .layer(header(header::CONTENT_SECURITY_POLICY, CSP))
        .layer(header(header::X_FRAME_OPTIONS, "DENY"))
        .layer(header(header::REFERRER_POLICY, "no-referrer"))
        .layer(header(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
}
