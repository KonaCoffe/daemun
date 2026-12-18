pub mod admin;
pub mod agents;
pub mod audit;
pub mod control;
pub mod fs;
pub mod listener;
pub mod livelog;
pub mod remote;
pub mod sessions;
mod sftp;
mod shell;
mod ssh;
pub mod terminal;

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
use russh::MethodKind;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, broadcast};

pub use ssh::SshHandler;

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
        }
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

pub fn ssh_config(cfg: &Config, host_key: PrivateKey) -> russh::server::Config {
    let idle = cfg.server.idle_timeout_secs;
    russh::server::Config {
        server_id: russh::SshId::Standard(
            format!("SSH-2.0-Daemun_{}", env!("CARGO_PKG_VERSION")).into(),
        ),
        // Public keys are for agents only (`agent:<name>`, §18.3); accounts use passwords.
        methods: (&[MethodKind::Password, MethodKind::PublicKey][..]).into(),
        auth_rejection_time: Duration::from_secs(1),
        auth_rejection_time_initial: Some(Duration::ZERO),
        max_auth_attempts: cfg.auth.max_attempts_per_conn,
        inactivity_timeout: (idle > 0).then(|| Duration::from_secs(idle)),
        // No SSH keepalives: russh sends them before authentication too, and an OpenSSH
        // client that is still waiting for its password then drops the connection
        // ("bad message during authentication: type 80"). TCP keepalives find dead
        // peers instead (`run_connection`).
        keepalive_interval: None,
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
    let _ = stream.set_nodelay(true);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(TCP_KEEPALIVE)
        .with_interval(TCP_KEEPALIVE / 3);
    let _ = socket2::SockRef::from(&stream).set_tcp_keepalive(&keepalive);
    tracing::debug!(%peer, "connection opened");
    let result = match russh::server::run_stream(config, stream, SshHandler::new(state, peer)).await
    {
        Ok(session) => session.await,
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => tracing::debug!(%peer, "connection closed"),
        Err(e) => tracing::debug!(%peer, error = %e, "connection ended with error"),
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
}
