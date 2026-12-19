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

use anyhow::{Context, bail};
use axum::Router;
use axum::http::{HeaderName, HeaderValue, header};
use daemun_core::config::WebConfig;
use daemun_server::admin::AdminService;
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
    pub sessions: Sessions,
    pub limiter: LoginLimiter,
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

async fn run(
    admin: Arc<AdminService>,
    cfg: WebConfig,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    let addr = check_listen(&cfg)?;
    let tls = match (&cfg.tls_cert, &cfg.tls_key) {
        (Some(cert), Some(key)) => Some(tls::acceptor(cert, key)?),
        _ => None,
    };
    let state = new_state(admin, &cfg, tls.is_some(), LOGIN_FAIL_DELAY, cancel.clone());
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding web console to {addr}"))?;
    let scheme = if tls.is_some() { "https" } else { "http" };
    tracing::info!(url = %format!("{scheme}://{addr}/"), "web console listening");

    match tls {
        Some(acceptor) => tls::serve(listener, acceptor, app, cancel).await,
        None => {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await?;
            Ok(())
        }
    }
}

/// Loopback is the default; any other address needs both TLS files (§12.4).
fn check_listen(cfg: &WebConfig) -> anyhow::Result<SocketAddr> {
    let tls = match (&cfg.tls_cert, &cfg.tls_key) {
        (Some(_), Some(_)) => true,
        (None, None) => false,
        _ => bail!("[web] needs both tls_cert and tls_key, or neither"),
    };
    let addr: SocketAddr = cfg
        .listen
        .parse()
        .with_context(|| format!("[web].listen '{}' is not an IP:port address", cfg.listen))?;
    if !addr.ip().is_loopback() && !tls {
        bail!(
            "refusing to serve the web console on {addr} without TLS: \
             set [web].tls_cert and tls_key, or listen on 127.0.0.1"
        );
    }
    Ok(addr)
}

pub(crate) fn new_state(
    admin: Arc<AdminService>,
    cfg: &WebConfig,
    secure: bool,
    fail_delay: Duration,
    cancel: CancellationToken,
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
        sessions: Sessions::default(),
        limiter: LoginLimiter::default(),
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
