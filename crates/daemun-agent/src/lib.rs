//! daemun-agent: a door from a Daemun server to this one (docs/DESIGN.md §18).
//!
//! The agent keeps one SSH connection *out* to Daemun and offers it as a tunnel. Every
//! channel Daemun opens on it carries a whole SSH session to the agent's own server, which
//! is Daemun's `SshHandler` with this server's exports as its mounts. The agent opens no
//! port of its own.

pub mod config;
pub mod enroll;
pub mod service;
pub mod update;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use daemun_core::agents::{
    FORWARD_ADDRESS, Grant, SERVICE_IDENTITY, UPDATE_MOUNT, UPDATE_SHARE, USER_PREFIX, carry,
};
use daemun_core::perm::Perm;
use daemun_core::shares::{Share, ShareDb, ShareKind};
use daemun_core::update::now_unix;
use daemun_core::users::{Mount, User, UserDb};
use daemun_server::fs::quota::QuotaRegistry;
use daemun_server::{SshHandler, State};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{MethodKind, client};
use serde::{Deserialize, Serialize};

pub use config::{AgentConfig, AgentDir, ExportDir};
pub use update::{Staged, Updater};

/// Keepalive to Daemun: every 30 s, given up after 3 unanswered (§18.6).
const KEEPALIVE: Duration = Duration::from_secs(30);
const KEEPALIVE_MAX: usize = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// What `tunnel.json` says: the tunnel of this version came up at this time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelState {
    pub version: String,
    pub since_unix: u64,
    pub pid: u32,
}

pub struct Agent {
    dir: AgentDir,
    cfg: AgentConfig,
    identity: PrivateKey,
    server: Arc<russh::server::Config>,
    state: Arc<State>,
    /// Who has come through the tunnel, with what Daemun allowed them; one account each.
    grants: Mutex<HashMap<String, Grant>>,
    updater: Arc<dyn Updater>,
}

/// Fills in the bits of a server config the inner server needs: `none` login only, no
/// timeouts of its own (the tunnel has keepalive).
fn inner_config(host_key: PrivateKey) -> russh::server::Config {
    russh::server::Config {
        server_id: russh::SshId::Standard(
            format!("SSH-2.0-DaemunAgent_{}", env!("CARGO_PKG_VERSION")).into(),
        ),
        methods: (&[MethodKind::None][..]).into(),
        auth_rejection_time: Duration::from_millis(200),
        auth_rejection_time_initial: Some(Duration::ZERO),
        inactivity_timeout: None,
        keepalive_interval: None,
        preferred: daemun_server::ALGORITHMS,
        keys: vec![host_key],
        nodelay: true,
        ..Default::default()
    }
}

impl Agent {
    pub fn load(dir: AgentDir) -> anyhow::Result<Arc<Self>> {
        Self::load_with(dir, update::default_updater())
    }

    /// [`Agent::load`] with another way to apply updates (tests).
    pub fn load_with(dir: AgentDir, updater: Arc<dyn Updater>) -> anyhow::Result<Arc<Self>> {
        let cfg = AgentConfig::load(&dir)?;
        for e in &cfg.exports {
            if let Err(e) = e.check() {
                tracing::warn!("{e:#}; it stays listed but cannot be opened");
            }
        }
        let identity = daemun_server::load_or_create_host_key(&dir.identity_key())?;
        let host_key = daemun_server::load_or_create_host_key(&dir.host_key())?;
        std::fs::create_dir_all(dir.root())
            .with_context(|| format!("creating {}", dir.root().display()))?;
        let mut shares = ShareDb::default();
        for e in &cfg.exports {
            shares.add(Share {
                name: e.name.clone(),
                kind: ShareKind::Local {
                    path: e.path.clone(),
                },
                quota: None,
                allow_symlink_create: false,
            })?;
        }
        let upload = update::upload_dir(&dir);
        std::fs::create_dir_all(&upload)
            .with_context(|| format!("creating {}", upload.display()))?;
        shares.add(Share {
            name: UPDATE_SHARE.into(),
            kind: ShareKind::Local { path: upload },
            quota: None,
            allow_symlink_create: false,
        })?;
        let quota = QuotaRegistry::new(dir.path().join("usage.toml"));
        let state = Arc::new(State::with_shares(UserDb::default(), shares, quota, 1));
        Ok(Arc::new(Self {
            server: Arc::new(inner_config(host_key)),
            dir,
            cfg,
            identity,
            state,
            grants: Mutex::default(),
            updater,
        }))
    }

    pub fn config(&self) -> &AgentConfig {
        &self.cfg
    }

    /// The account `identity` gets here: the empty root, read-only, with each export
    /// mounted below it at the export's rights. Daemun's grant narrows everything (§18.4).
    fn account(&self, identity: &str, grant: Grant) -> User {
        User {
            name: identity.to_string(),
            hash: String::new(),
            home: self.dir.root(),
            perm: grant.perm,
            enabled: true,
            shell: self.cfg.shell && grant.shell,
            quota: None,
            home_perm: Some(Perm {
                read: true,
                ..Perm::default()
            }),
            agents: Vec::new(),
            keys: Vec::new(),
            key_only: false,
            mounts: self
                .cfg
                .exports
                .iter()
                .map(|e| Mount {
                    path: format!("/{}", e.name),
                    share: e.name.clone(),
                    sub: None,
                    perm: e.perm,
                })
                .chain(grant.service.then(|| Mount {
                    path: UPDATE_MOUNT.into(),
                    share: UPDATE_SHARE.into(),
                    sub: None,
                    perm: Perm::ALL,
                }))
                .collect(),
        }
    }

    /// A command from Daemun itself: only `update` (§18.7).
    async fn service_command(self: Arc<Self>, command: String) -> Result<String, String> {
        let staged = update::parse_command(&self.dir, &command).map_err(|e| format!("{e:#}"))?;
        let agent = self.clone();
        let started = {
            let staged = staged.clone();
            tokio::task::spawn_blocking(move || agent.updater.start(&agent.dir, &staged)).await
        };
        // The candidate was copied next to the exe, or refused: either way it is done with.
        let _ = std::fs::remove_file(&staged.path);
        let started = match started {
            Ok(r) => r.map_err(|e| format!("{e:#}")),
            Err(e) => Err(format!("the update check stopped: {e}")),
        };
        match &started {
            Ok(s) => {
                tracing::info!(target: "audit", user = SERVICE_IDENTITY, op = "agent-update", path = %format!("{} -> {}", s.from, s.to));
            }
            Err(e) => {
                tracing::warn!(target: "audit", user = SERVICE_IDENTITY, op = "agent-update-refused", path = %e);
            }
        }
        let started = started?;
        serde_json::to_string(&started).map_err(|e| e.to_string())
    }

    /// Makes sure `identity` has its account with this grant.
    fn admit(&self, identity: &str, grant: Grant) {
        let mut grants = self.grants.lock().expect("grants poisoned");
        if grants.get(identity) == Some(&grant) {
            return;
        }
        grants.insert(identity.to_string(), grant);
        let users = grants.iter().map(|(n, g)| self.account(n, *g)).collect();
        self.state.replace_users(UserDb::from_users(users));
    }

    /// Serves one tunnel channel: an SSH session for `identity`.
    fn serve_channel(
        self: &Arc<Self>,
        channel: russh::Channel<client::Msg>,
        identity: String,
        grant: Grant,
    ) {
        self.admit(&identity, grant);
        let peer = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        let mut handler = SshHandler::tunneled(self.state.clone(), peer, identity.clone());
        if grant.service {
            let agent = self.clone();
            handler = handler.with_service_exec(Arc::new(move |command| {
                Box::pin(agent.clone().service_command(command))
            }));
        }
        let config = self.server.clone();
        tokio::spawn(async move {
            let result =
                match russh::server::run_stream(config, channel.into_stream(), handler).await {
                    Ok(session) => session.await,
                    Err(e) => Err(e),
                };
            if let Err(e) = result {
                tracing::debug!(identity = %identity, error = %e, "tunnel session ended with an error");
            }
        });
    }

    /// Serves one tunnel channel that carries SFTP itself (`carry::SFTP`).
    fn serve_sftp(
        self: &Arc<Self>,
        channel: russh::Channel<client::Msg>,
        identity: String,
        grant: Grant,
    ) {
        self.admit(&identity, grant);
        let peer = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        let state = self.state.clone();
        tokio::spawn(async move {
            if let Err(e) =
                daemun_server::serve_sftp(state, &identity, peer, channel.into_stream()).await
            {
                tracing::warn!(identity = %identity, error = %e, "SFTP channel ended with an error");
            }
        });
    }

    /// Connects, reports and offers the tunnel, again and again until `shutdown`
    /// (§18.6: backoff from 1 s to 60 s with jitter).
    pub async fn run(self: Arc<Self>, shutdown: impl std::future::Future<Output = ()>) {
        tokio::pin!(shutdown);
        let mut wait = BACKOFF_MIN;
        loop {
            let started = Instant::now();
            let result = tokio::select! {
                r = self.clone().once() => r,
                () = &mut shutdown => return,
            };
            match result {
                Ok(()) => tracing::info!("the tunnel closed; connecting again"),
                Err(e) => tracing::warn!("tunnel to {}:{}: {e:#}", self.cfg.server, self.cfg.port),
            }
            // A tunnel that was up for a while starts over from the shortest wait.
            if started.elapsed() > BACKOFF_MAX {
                wait = BACKOFF_MIN;
            }
            let jitter = rand::random_range(0..=wait.as_millis() as u64 / 4);
            let pause = wait + Duration::from_millis(jitter);
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = &mut shutdown => return,
            }
            wait = (wait * 2).min(BACKOFF_MAX);
        }
    }

    /// One connection: until it closes or fails.
    async fn once(self: Arc<Self>) -> anyhow::Result<()> {
        let config = Arc::new(client::Config {
            keepalive_interval: Some(KEEPALIVE),
            keepalive_max: KEEPALIVE_MAX,
            inactivity_timeout: None,
            preferred: daemun_server::ALGORITHMS,
            client_id: russh::SshId::Standard(
                format!("SSH-2.0-DaemunAgent_{}", env!("CARGO_PKG_VERSION")).into(),
            ),
            ..Default::default()
        });
        let handler = Tunnel {
            agent: self.clone(),
            expected: self.cfg.server_key.clone(),
        };
        let addr = (self.cfg.server.as_str(), self.cfg.port);
        let mut ssh = tokio::time::timeout(CONNECT_TIMEOUT, client::connect(config, addr, handler))
            .await
            .map_err(|_| anyhow!("no answer in {}s", CONNECT_TIMEOUT.as_secs()))??;
        let user = format!("{USER_PREFIX}{}", self.cfg.name);
        let ok = ssh
            .authenticate_publickey(
                user,
                PrivateKeyWithHashAlg::new(Arc::new(self.identity.clone()), None),
            )
            .await?
            .success();
        if !ok {
            bail!("Daemun refused this agent's key (removed, or enrolled again elsewhere?)");
        }
        let hello = serde_json::to_string(&self.cfg.hello())?;
        enroll::exec(&ssh, &format!("hello {hello}"))
            .await
            .context("reporting to Daemun")?;
        ssh.tcpip_forward(FORWARD_ADDRESS, 0)
            .await
            .context("Daemun refused the tunnel")?;
        tracing::info!(server = %self.cfg.server, port = self.cfg.port, "tunnel up");
        let state = TunnelState {
            version: env!("CARGO_PKG_VERSION").into(),
            since_unix: now_unix(),
            pid: std::process::id(),
        };
        if let Err(e) =
            daemun_core::fsutil::write_atomic(&self.dir.tunnel_file(), &serde_json::to_vec(&state)?)
        {
            tracing::warn!("cannot write {}: {e:#}", self.dir.tunnel_file().display());
        }
        while !ssh.is_closed() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }
}

/// The client side of the connection to Daemun.
struct Tunnel {
    agent: Arc<Agent>,
    expected: String,
}

impl client::Handler for Tunnel {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
            PublicKeyOrCertificate::Certificate(_) => return Ok(false),
        }
        .to_string();
        if fp != self.expected {
            tracing::error!(expected = %self.expected, offered = %fp, "the server's host key is not the enrolled Daemun's; not connecting");
        }
        Ok(fp == self.expected)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        originator_address: &str,
        originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let identity = originator_address.trim();
        let ok = connected_address == FORWARD_ADDRESS
            && !identity.is_empty()
            && identity.len() <= 64
            && (identity == SERVICE_IDENTITY
                || daemun_core::users::validate_name(identity).is_ok());
        if !ok {
            tracing::warn!(
                identity,
                "refused a tunnel channel that names no valid account"
            );
            return Ok(()); // dropping `reply` refuses the channel
        }
        let grant = Grant::from_bits(originator_port);
        // Only Daemun itself may claim to be Daemun.
        if grant.service != (identity == SERVICE_IDENTITY) {
            tracing::warn!(
                identity,
                "refused a tunnel channel with a mismatched service flag"
            );
            return Ok(());
        }
        match connected_port {
            carry::SSH => {
                reply.accept().await;
                self.agent
                    .serve_channel(channel, identity.to_string(), grant);
            }
            // SFTP without inner SSH: Daemun's own share connections only. Anyone else
            // (a `-J` client, the web terminal) keeps end-to-end SSH.
            carry::SFTP if identity == SERVICE_IDENTITY => {
                reply.accept().await;
                self.agent.serve_sftp(channel, identity.to_string(), grant);
            }
            _ => {
                tracing::warn!(
                    identity,
                    connected_port,
                    "refused a tunnel channel of an unknown kind"
                );
            }
        }
        Ok(())
    }
}
