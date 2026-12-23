pub mod admin;
pub mod agents;
pub mod audit;
pub mod control;
pub mod fs;
pub mod limits;
pub mod listener;
pub mod livelog;
mod read_ahead;
pub mod remote;
pub mod retention;
pub mod sessions;
mod sftp;
mod shell;
mod ssh;
pub mod terminal;

use std::borrow::Cow;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Context;
use daemun_core::api::Event;
use daemun_core::config::Config;
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::{MethodKind, Preferred, cipher, compression, kex, mac};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, broadcast};

pub use ssh::SshHandler;

/// Serves the SFTP subsystem for `user` straight on `stream`, with no SSH around it: for
/// an agent's tunnel channel from Daemun, whose outer connection already encrypts it and
/// authenticates both ends (docs/DESIGN.md §18.1). The account's folders and permissions
/// apply as on an SSH session.
pub async fn serve_sftp<S>(
    state: Arc<State>,
    user: &str,
    peer: SocketAddr,
    stream: S,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let fs = fs::UserFs::new(state, user.to_string())
        .await
        .map_err(|e| anyhow::anyhow!("cannot open the folders of '{user}': {e}"))?;
    let stream = read_ahead::ReadAhead::new(stream);
    russh_sftp::server::run(stream, sftp::SftpHandler::new(fs, peer, None)).await;
    Ok(())
}

use crate::fs::quota::QuotaRegistry;
use crate::sessions::SessionRegistry;

/// State shared by every connection.
pub struct State {
    users: RwLock<Arc<UserDb>>,
    shares: RwLock<Arc<ShareDb>>,
    /// Bumped on every account or share change; sessions rebuild their mount tables on it.
    fs_generation: AtomicU64,
    pub quota: QuotaRegistry,
    hasher: Semaphore,
    pub sessions: SessionRegistry,
    events: broadcast::Sender<Event>,
    /// Connection pools of remote shares.
    pub remotes: remote::Remotes,
    /// Enrolled agents and their tunnels.
    pub agents: Arc<agents::Hub>,
    /// Connections and failed logins one client may have.
    pub limits: Arc<limits::Limits>,
}

impl State {
    pub fn new(users: UserDb, hash_concurrency: usize) -> Self {
        Self::with_shares(
            users,
            ShareDb::default(),
            QuotaRegistry::new(Default::default()),
            hash_concurrency,
        )
    }

    pub fn with_shares(
        users: UserDb,
        shares: ShareDb,
        quota: QuotaRegistry,
        hash_concurrency: usize,
    ) -> Self {
        quota.sync(&users, &shares); // scans are started by the caller (see `rescan`)
        let events = broadcast::channel(256).0;
        let agents = Arc::new(agents::Hub::new(Some(events.clone())));
        let remotes = remote::Remotes::new(Some(events.clone()));
        remotes.set_agents(agents.clone());
        Self {
            users: RwLock::new(Arc::new(users)),
            shares: RwLock::new(Arc::new(shares)),
            fs_generation: AtomicU64::new(0),
            quota,
            hasher: Semaphore::new(hash_concurrency.max(1)),
            sessions: SessionRegistry::new(),
            remotes,
            agents,
            events,
            limits: Arc::default(),
        }
    }

    /// Takes the connection limits from `cfg` instead of the defaults.
    pub fn with_limits(mut self, cfg: &Config) -> Self {
        self.limits = Arc::new(limits::Limits::new(cfg));
        self
    }

    /// Sends to whoever listens (the web console's SSE); dropped when nobody does.
    pub fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn users(&self) -> Arc<UserDb> {
        self.users.read().expect("users lock poisoned").clone()
    }

    pub fn shares(&self) -> Arc<ShareDb> {
        self.shares.read().expect("shares lock poisoned").clone()
    }

    pub fn fs_generation(&self) -> u64 {
        self.fs_generation.load(Ordering::Acquire)
    }

    /// Swaps in a new account list. Logged-in sessions keep their login but pick up
    /// mount and permission changes on their next request.
    pub fn replace_users(self: &Arc<Self>, users: UserDb) {
        *self.users.write().expect("users lock poisoned") = Arc::new(users);
        self.files_changed();
    }

    pub fn replace_shares(self: &Arc<Self>, shares: ShareDb) {
        *self.shares.write().expect("shares lock poisoned") = Arc::new(shares);
        self.files_changed();
    }

    fn files_changed(self: &Arc<Self>) {
        let rescan = self.quota.sync(&self.users(), &self.shares());
        let live = self
            .shares()
            .shares()
            .iter()
            .filter(|s| s.kind.is_remote())
            .map(|s| (s.name.to_lowercase(), s.kind.fingerprint()))
            .collect();
        self.remotes.retain(&live);
        self.fs_generation.fetch_add(1, Ordering::AcqRel);
        self.rescan(rescan);
    }

    /// Recounts quota usage in the background.
    pub fn rescan(self: &Arc<Self>, which: Vec<Arc<crate::fs::quota::Usage>>) {
        if which.is_empty() || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            for u in which {
                state.quota.scan(&u);
            }
        });
    }
}

/// Loads the Ed25519 host key, generating and saving one on first run.
pub fn load_or_create_host_key(path: &Path) -> anyhow::Result<PrivateKey> {
    if path.exists() {
        return russh::keys::load_secret_key(path, None)
            .with_context(|| format!("loading host key {}", path.display()));
    }
    let key =
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).context("generating host key")?;
    let pem = key
        .to_openssh(LineEnding::LF)
        .context("encoding host key")?;
    daemun_core::fsutil::write_atomic(path, pem.as_bytes())?;
    tracing::info!(path = %path.display(), "generated new Ed25519 host key");
    Ok(key)
}

pub fn fingerprint(key: &PrivateKey) -> String {
    key.public_key().fingerprint(HashAlg::Sha256).to_string()
}

/// Silence on a connection before the OS starts probing whether the client is still there.
const TCP_KEEPALIVE: Duration = Duration::from_secs(60);

/// What Daemun and its agents offer in every key exchange, as server and as client (§5).
/// Written out because russh's own default list follows its cargo features, and a workspace
/// build shares those between all programs: what `daemun-client` turns on for other servers
/// must not change what this one offers, or which host key a trusted SFTP share shows.
pub const ALGORITHMS: Preferred = Preferred {
    kex: Cow::Borrowed(&[
        kex::CURVE25519,
        kex::CURVE25519_PRE_RFC_8731,
        kex::EXTENSION_SUPPORT_AS_CLIENT,
        kex::EXTENSION_SUPPORT_AS_SERVER,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
    ]),
    key: Cow::Borrowed(&[
        Algorithm::Ed25519,
        Algorithm::Rsa {
            hash: Some(HashAlg::Sha512),
        },
        Algorithm::Rsa {
            hash: Some(HashAlg::Sha256),
        },
        Algorithm::Rsa { hash: None },
    ]),
    host_key_certificates: Cow::Borrowed(&[]),
    cipher: Cow::Borrowed(&[
        cipher::CHACHA20_POLY1305,
        cipher::AES_256_GCM,
        cipher::AES_256_CTR,
        cipher::AES_192_CTR,
        cipher::AES_128_CTR,
    ]),
    mac: Cow::Borrowed(&[
        mac::HMAC_SHA512_ETM,
        mac::HMAC_SHA256_ETM,
        mac::HMAC_SHA512,
        mac::HMAC_SHA256,
    ]),
    compression: Cow::Borrowed(&[compression::NONE]),
};

/// Keys a client may offer on one connection before it is cut off.
const KEY_OFFERS: usize = 10;

pub fn ssh_config(cfg: &Config, host_key: PrivateKey) -> russh::server::Config {
    let idle = cfg.server.idle_timeout_secs;
    russh::server::Config {
        server_id: russh::SshId::Standard(
            format!("SSH-2.0-Daemun_{}", env!("CARGO_PKG_VERSION")).into(),
        ),
        methods: (&[MethodKind::Password, MethodKind::PublicKey][..]).into(),
        auth_rejection_time: Duration::from_secs(1),
        auth_rejection_time_initial: Some(Duration::ZERO),
        // russh counts the opening `none` and every key the client offers and we do not know
        // too; the handler counts wrong passwords itself (`max_attempts_per_conn`).
        max_auth_attempts: match cfg.auth.max_attempts_per_conn {
            0 => 0,
            n => n + KEY_OFFERS,
        },
        inactivity_timeout: (idle > 0).then(|| Duration::from_secs(idle)),
        // No SSH keepalives: russh sends them before authentication too, and an OpenSSH
        // client that is still waiting for its password then drops the connection
        // ("bad message during authentication: type 80"). TCP keepalives find dead
        // peers instead (`run_connection`).
        keepalive_interval: None,
        preferred: ALGORITHMS,
        keys: vec![host_key],
        nodelay: true,
        ..Default::default()
    }
}

/// Accepts connections until `shutdown` resolves. Sessions already running keep going.
pub async fn serve(
    listener: TcpListener,
    config: Arc<russh::server::Config>,
    state: Arc<State>,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    continue;
                }
            },
            () = &mut shutdown => return Ok(()),
        };
        tokio::spawn(run_connection(stream, peer, config.clone(), state.clone()));
    }
}

async fn run_connection(
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    config: Arc<russh::server::Config>,
    state: Arc<State>,
) {
    // Dropping the stream (on return) closes the connection.
    let Some(_admitted) = state.limits.admit(peer.ip()) else {
        tracing::debug!(%peer, "too many connections: dropped");
        return;
    };
    let _ = stream.set_nodelay(true);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(TCP_KEEPALIVE)
        .with_interval(TCP_KEEPALIVE / 3);
    let _ = socket2::SockRef::from(&stream).set_tcp_keepalive(&keepalive);
    tracing::debug!(%peer, "connection opened");
    // A client that never logs in would otherwise hold its place until the idle timeout,
    // and one that never sends its version line, forever.
    let deadline = tokio::time::Instant::now() + state.limits.login_timeout;
    let logged_in = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler = SshHandler::new(state, peer).on_login(logged_in.clone());
    let started = tokio::time::timeout_at(
        deadline,
        russh::server::start_stream(config, stream, handler),
    );
    let session = match started.await {
        Ok(Ok((_, session))) => session,
        Ok(Err(e)) => {
            tracing::debug!(%peer, error = %e, "connection ended with error");
            return;
        }
        Err(_) => {
            tracing::debug!(%peer, "no SSH greeting in time: dropped");
            return;
        }
    };
    tokio::pin!(session);
    let result = tokio::select! {
        r = &mut session => r,
        () = tokio::time::sleep_until(deadline) => {
            if !logged_in.load(Ordering::SeqCst) {
                tracing::debug!(%peer, "no login in time: dropped");
                return;
            }
            session.await
        }
    };
    match result {
        Ok(()) => tracing::debug!(%peer, "connection closed"),
        Err(e) => tracing::debug!(%peer, error = %e, "connection ended with error"),
    }
}

/// Waits for Ctrl+C, and on Unix also for SIGTERM (what `docker stop`, systemd and launchd
/// send), so a foreground run shuts down cleanly under a service manager.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_ssh_keepalive_while_a_client_types_its_password() {
        let dir = tempfile::tempdir().unwrap();
        let key = load_or_create_host_key(&dir.path().join("hostkey")).unwrap();
        assert!(
            ssh_config(&Config::default(), key)
                .keepalive_interval
                .is_none()
        );
    }

    /// Reads until the server closes the connection; fails if it is still open after `wait`.
    async fn closed_within(stream: &mut tokio::net::TcpStream, wait: Duration) -> bool {
        use tokio::io::AsyncReadExt;
        let mut buf = [0u8; 1024];
        tokio::time::timeout(wait, async {
            while stream.read(&mut buf).await.is_ok_and(|n| n > 0) {}
        })
        .await
        .is_ok()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn clients_that_do_not_log_in_or_crowd_in_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let key = load_or_create_host_key(&dir.path().join("hostkey")).unwrap();
        let mut cfg = Config::default();
        cfg.server.login_timeout_secs = 1;
        cfg.server.max_connections_per_ip = 2;
        let state = Arc::new(State::new(UserDb::default(), 1).with_limits(&cfg));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(
            listener,
            Arc::new(ssh_config(&cfg, key)),
            state,
            std::future::pending(),
        ));
        // Admitted once the server's version line arrives.
        let admitted = || async {
            use tokio::io::AsyncReadExt;
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            assert!(s.read(&mut [0u8; 64]).await.unwrap() > 0);
            s
        };
        let connect = || tokio::net::TcpStream::connect(addr);
        let (mut a, mut b) = (admitted().await, admitted().await);
        // A third from the same address is turned away at once.
        let mut c = connect().await.unwrap();
        assert!(closed_within(&mut c, Duration::from_millis(500)).await);
        // The two that never said a word are dropped after the login timeout.
        assert!(closed_within(&mut a, Duration::from_secs(5)).await);
        assert!(closed_within(&mut b, Duration::from_secs(5)).await);
    }
}
