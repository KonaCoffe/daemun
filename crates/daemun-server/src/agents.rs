//! Daemun's side of agent tunnels (docs/DESIGN.md §18).
//!
//! An agent keeps one SSH connection to Daemun open and asks for `tcpip-forward` on
//! [`FORWARD_ADDRESS`]. Each time Daemun needs the agent's server (a mount, `ssh -J`, an
//! update, a web terminal) it opens a `forwarded-tcpip` channel on that connection. The
//! channel's originator says who it is for and what they may do; the agent enforces it.
//!
//! The hub is the only writer of `agents.toml` while the server runs.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use daemun_core::agents::{
    Agent, AgentDb, EnrollRequest, FORWARD_ADDRESS, Grant, Hello, Pending, SERVICE_IDENTITY,
    TOKEN_TTL_SECS, UPDATE_FILE, UPDATE_MOUNT, UpdateStarted, carry,
};
use daemun_core::api::{AgentInfo, AgentUpdateResult, Event};
use daemun_core::update::now_unix;
use russh::keys::{HashAlg, PublicKey, PublicKeyOrCertificate};
use russh::server::{Handle, Msg};
use russh::{Channel, Disconnect, client};
use tokio::sync::broadcast;

/// The live tunnel of one agent.
struct Live {
    conn: u64,
    handle: Handle,
    peer: SocketAddr,
    since_unix: u64,
}

pub struct Hub {
    db: RwLock<Arc<AgentDb>>,
    path: OnceLock<PathBuf>,
    /// Serializes read-change-save of `agents.toml`.
    edit: Mutex<()>,
    live: Mutex<HashMap<String, Live>>,
    next_conn: AtomicU64,
    events: Option<broadcast::Sender<Event>>,
}

/// Parses an OpenSSH public key line.
pub fn parse_key(line: &str) -> anyhow::Result<PublicKey> {
    PublicKey::from_openssh(line.trim()).map_err(|e| anyhow!("not an OpenSSH public key: {e}"))
}

pub fn key_fingerprint(line: &str) -> Option<String> {
    parse_key(line)
        .ok()
        .map(|k| k.fingerprint(HashAlg::Sha256).to_string())
}

impl Hub {
    pub fn new(events: Option<broadcast::Sender<Event>>) -> Self {
        Self {
            db: RwLock::new(Arc::new(AgentDb::default())),
            path: OnceLock::new(),
            edit: Mutex::new(()),
            live: Mutex::default(),
            next_conn: AtomicU64::new(1),
            events,
        }
    }

    /// Takes the loaded file and where to save it. Called once at startup.
    pub fn load(&self, path: PathBuf, db: AgentDb) {
        *self.db.write().expect("agent db poisoned") = Arc::new(db);
        let _ = self.path.set(path);
    }

    pub fn db(&self) -> Arc<AgentDb> {
        self.db.read().expect("agent db poisoned").clone()
    }

    /// Read, change, save, swap in. The change sees the current file.
    pub fn edit<T>(&self, f: impl FnOnce(&mut AgentDb) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let _guard = self.edit.lock().expect("agent edit lock poisoned");
        let mut db = (*self.db()).clone();
        let out = f(&mut db)?;
        if let Some(path) = self.path.get() {
            db.save(path)?;
        }
        *self.db.write().expect("agent db poisoned") = Arc::new(db);
        Ok(out)
    }

    fn lock_live(&self) -> std::sync::MutexGuard<'_, HashMap<String, Live>> {
        self.live.lock().expect("agent registry poisoned")
    }

    pub fn is_online(&self, name: &str) -> bool {
        self.lock_live().contains_key(&name.to_lowercase())
    }

    pub fn info(&self, agent: &Agent) -> AgentInfo {
        let live = self.lock_live();
        let l = live.get(&agent.name.to_lowercase());
        AgentInfo {
            name: agent.name.clone(),
            enrolled: agent.enrolled(),
            online: l.is_some(),
            peer: l.map(|l| l.peer.to_string()),
            connected_unix: l.map(|l| l.since_unix),
            last_seen_unix: agent.last_seen_unix,
            version: agent.version.clone(),
            shell: agent.shell,
            exports: agent.exports.clone(),
            host_key: agent.host_key.as_deref().and_then(key_fingerprint),
            enroll_expires_unix: agent.enroll.as_ref().map(|p| p.expires_unix),
        }
    }

    pub fn list(&self) -> Vec<AgentInfo> {
        let db = self.db();
        db.agents().iter().map(|a| self.info(a)).collect()
    }

    fn changed(&self, name: &str) {
        let Some(tx) = &self.events else { return };
        if let Some(a) = self.db().get(name) {
            let _ = tx.send(Event::AgentHealth {
                agent: self.info(a),
            });
        }
    }

    // ---- login and reports (called from the SSH handler) ----

    /// Whether `key` is the enrolled identity of `name`.
    pub fn identity_matches(&self, name: &str, key: &PublicKey) -> bool {
        let db = self.db();
        db.get(name)
            .and_then(|a| a.identity.as_deref())
            .and_then(|line| parse_key(line).ok())
            .is_some_and(|k| k.key_data() == key.key_data())
    }

    pub fn token_matches(&self, name: &str, secret: &str) -> bool {
        self.db()
            .get(name)
            .is_some_and(|a| a.check_secret(secret, now_unix()))
    }

    /// `exec enroll <json>` on a connection logged in with the token. Uses the token up.
    pub fn enroll(&self, name: &str, secret: &str, req: &EnrollRequest) -> anyhow::Result<()> {
        parse_key(&req.identity).context("identity key")?;
        parse_key(&req.host_key).context("host key")?;
        check_hello(&req.hello)?;
        self.edit(|db| {
            let a = db.get_mut(name).context("the agent was removed")?;
            // Checked again under the lock: one token, one enrollment.
            if !a.check_secret(secret, now_unix()) {
                bail!("the token was used or has expired");
            }
            a.enroll = None;
            a.identity = Some(req.identity.trim().to_string());
            a.host_key = Some(req.host_key.trim().to_string());
            apply_hello(a, &req.hello);
            Ok(())
        })?;
        // A connection with the keys of before (rekey) has no business staying.
        self.disconnect(name, "the agent enrolled again");
        self.changed(name);
        Ok(())
    }

    /// `exec hello <json>` on a connection logged in with the identity key.
    pub fn hello(&self, name: &str, hello: &Hello) -> anyhow::Result<()> {
        check_hello(hello)?;
        self.edit(|db| {
            let a = db.get_mut(name).context("the agent was removed")?;
            apply_hello(a, hello);
            Ok(())
        })?;
        self.changed(name);
        Ok(())
    }

    /// The agent's `tcpip-forward`: its connection becomes the tunnel. A newer connection
    /// wins; the older one (often half dead after a network change) is closed.
    pub fn attach(&self, name: &str, handle: Handle, peer: SocketAddr) -> u64 {
        let conn = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let old = self.lock_live().insert(
            name.to_lowercase(),
            Live {
                conn,
                handle,
                peer,
                since_unix: now_unix(),
            },
        );
        if let Some(old) = old {
            tracing::info!(agent = %name, "agent connected again; closing its older connection");
            close(old.handle, "replaced by a newer connection");
        }
        tracing::info!(target: "audit", user = %format!("agent:{name}"), peer = %peer, op = "agent-online", path = "");
        self.changed(name);
        conn
    }

    /// The connection `conn` ended.
    pub fn detach(&self, name: &str, conn: u64, peer: SocketAddr) {
        let mut live = self.lock_live();
        let key = name.to_lowercase();
        if live.get(&key).is_some_and(|l| l.conn == conn) {
            live.remove(&key);
            drop(live);
            tracing::info!(target: "audit", user = %format!("agent:{name}"), peer = %peer, op = "agent-offline", path = "");
            self.changed(name);
        }
    }

    /// Closes the agent's tunnel at once (removal, rekey).
    pub fn disconnect(&self, name: &str, why: &str) {
        if let Some(l) = self.lock_live().remove(&name.to_lowercase()) {
            close(l.handle, why);
        }
    }

    // ---- administration ----

    /// Registers `name` (or renews its token) and returns the token's secret.
    pub fn issue_token(&self, name: &str, rekey: bool) -> anyhow::Result<(String, u64)> {
        let secret = daemun_core::agents::new_secret()?;
        let expires = now_unix() + TOKEN_TTL_SECS;
        let pending = Pending {
            secret_sha256: daemun_core::agents::sha256_hex(secret.as_bytes()),
            expires_unix: expires,
        };
        self.edit(|db| {
            match db.get_mut(name) {
                Some(a) if rekey => a.enroll = Some(pending),
                Some(_) => bail!("agent '{name}' already exists; use rekey for a new token"),
                None if rekey => bail!("no such agent '{name}'"),
                None => {
                    let mut a = Agent::new(name);
                    a.enroll = Some(pending);
                    db.add(a)?;
                }
            }
            Ok(())
        })?;
        Ok((secret, expires))
    }

    /// Forgets the agent and cuts its tunnel; its keys no longer log in.
    pub fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.edit(|db| {
            if !db.remove(name) {
                bail!("no such agent '{name}'");
            }
            Ok(())
        })?;
        self.disconnect(name, "the agent was removed");
        if let Some(tx) = &self.events {
            let _ = tx.send(Event::AgentRemoved {
                name: name.to_string(),
            });
        }
        Ok(())
    }

    // ---- channels to the agent ----

    /// Opens a tunnel channel to the agent's SSH server for `identity` with `grant`.
    pub async fn open(
        &self,
        name: &str,
        identity: &str,
        grant: Grant,
    ) -> anyhow::Result<Channel<Msg>> {
        Ok(self.open_kind(name, carry::SSH, identity, grant).await?.1)
    }

    /// A channel that carries SFTP for Daemun itself, no inner SSH (`carry::SFTP`).
    /// Only for an agent that said it serves it (`Hello::direct_sftp`).
    pub async fn open_sftp(&self, name: &str) -> anyhow::Result<(u64, Channel<Msg>)> {
        self.open_kind(name, carry::SFTP, SERVICE_IDENTITY, Grant::service())
            .await
    }

    /// A tunnel channel that carries `kind` (see `carry`), and which connection of the
    /// agent it is on (see [`Hub::live_conn`]). The agent decides what it accepts.
    pub async fn open_kind(
        &self,
        name: &str,
        kind: u32,
        identity: &str,
        grant: Grant,
    ) -> anyhow::Result<(u64, Channel<Msg>)> {
        let (conn, handle) = self
            .lock_live()
            .get(&name.to_lowercase())
            .map(|l| (l.conn, l.handle.clone()))
            .with_context(|| format!("agent '{name}' is not connected"))?;
        let channel = handle
            .channel_open_forwarded_tcpip(FORWARD_ADDRESS, kind, identity, grant.to_bits())
            .await
            .map_err(|e| anyhow!("agent '{name}' refused the channel: {e}"))?;
        Ok((conn, channel))
    }

    /// Which connection is the agent's tunnel now; a channel opened on an earlier one is
    /// gone with it.
    pub fn live_conn(&self, name: &str) -> Option<u64> {
        self.lock_live().get(&name.to_lowercase()).map(|l| l.conn)
    }

    /// An SSH session with the agent's server over a tunnel channel: its host key checked
    /// against the one pinned at enrollment, logged in as `identity` (`none`).
    pub async fn connect_inner(
        &self,
        name: &str,
        identity: &str,
        grant: Grant,
    ) -> anyhow::Result<client::Handle<PinnedKey>> {
        let expected = self
            .db()
            .get(name)
            .and_then(|a| a.host_key.clone())
            .with_context(|| format!("agent '{name}' is not enrolled"))?;
        let expected = parse_key(&expected)?;
        let channel = self.open(name, identity, grant).await?;
        let config = Arc::new(client::Config {
            inactivity_timeout: None,
            preferred: crate::ALGORITHMS,
            ..Default::default()
        });
        let mut ssh = client::connect_stream(config, channel.into_stream(), PinnedKey(expected))
            .await
            .map_err(|e| anyhow!("agent '{name}': {e}"))?;
        let ok = ssh
            .authenticate_none(identity)
            .await
            .map_err(|e| anyhow!("agent '{name}': login: {e}"))?
            .success();
        if !ok {
            bail!("agent '{name}' refused the login of '{identity}'");
        }
        Ok(ssh)
    }

    /// A shell on the agent, for the web console terminal (M15): `identity` is who it is
    /// for (audited by the agent), `grant` should carry [`Grant::shell`]. The agent still
    /// refuses unless it was enrolled with `--shell`.
    pub async fn open_shell(
        &self,
        name: &str,
        identity: &str,
        grant: Grant,
        cols: u32,
        rows: u32,
    ) -> anyhow::Result<AgentShell> {
        let ssh = self.connect_inner(name, identity, grant).await?;
        let channel = ssh.channel_open_session().await?;
        channel
            .request_pty(true, "xterm-256color", cols, rows, 0, 0, &[])
            .await?;
        channel.request_shell(true).await?;
        Ok(AgentShell { ssh, channel })
    }

    // ---- updates (§18.7) ----

    /// Puts `exe` on the agent as the service identity, asks it to update, and waits up to
    /// `wait` for its tunnel to come back from the new version.
    pub async fn update(
        &self,
        name: &str,
        exe: &[u8],
        sha256: &str,
        allow_downgrade: bool,
        wait: Duration,
    ) -> AgentUpdateResult {
        let result = |ok, version, message: String| AgentUpdateResult {
            name: name.to_string(),
            version,
            ok,
            message,
        };
        let before = self.conn_id(name);
        let started = match self.hand_update(name, exe, sha256, allow_downgrade).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(target: "audit", user = "", peer = "admin", op = "agent-update-failed", path = %format!("{name}: {e:#}"));
                return result(false, None, format!("{e:#}"));
            }
        };
        tracing::info!(target: "audit", user = "", peer = "admin", op = "agent-update", path = %format!("{name} {} -> {}", started.from, started.to));
        let deadline = tokio::time::Instant::now() + wait;
        while tokio::time::Instant::now() < deadline {
            if self.came_back(name, &started.to, before) {
                return result(
                    true,
                    Some(started.to.clone()),
                    format!("{} -> {}", started.from, started.to),
                );
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let now = self.db().get(name).and_then(|a| a.version.clone());
        result(
            false,
            now.clone(),
            format!(
                "it took {} -> {} but did not come back with {} within {}s (now {}); the \
                 agent puts the old version back by itself when the new one does not connect",
                started.from,
                started.to,
                started.to,
                wait.as_secs(),
                now.as_deref().unwrap_or("offline")
            ),
        )
    }

    /// Upload and `exec update`; the agent's answer once its checks pass.
    async fn hand_update(
        &self,
        name: &str,
        exe: &[u8],
        sha256: &str,
        allow_downgrade: bool,
    ) -> anyhow::Result<UpdateStarted> {
        use tokio::io::AsyncWriteExt;
        let ssh = self
            .connect_inner(name, SERVICE_IDENTITY, Grant::service())
            .await?;
        let channel = ssh.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        let sftp = russh_sftp::client::SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| anyhow!("SFTP to the agent: {e}"))?;
        let path = format!("{UPDATE_MOUNT}/{UPDATE_FILE}");
        let mut file = sftp
            .create(&path)
            .await
            .map_err(|e| anyhow!("uploading {path}: {e}"))?;
        file.write_all(exe)
            .await
            .with_context(|| format!("uploading {path}"))?;
        file.shutdown()
            .await
            .with_context(|| format!("uploading {path}"))?;
        drop(file);
        let _ = sftp.close().await;

        let mut channel = ssh.channel_open_session().await?;
        let mut command = format!("update {sha256}");
        if allow_downgrade {
            command.push_str(" --allow-downgrade");
        }
        channel.exec(true, command).await?;
        let (mut out, mut err, mut code) = (Vec::new(), Vec::new(), None);
        while let Some(msg) = channel.wait().await {
            match msg {
                russh::ChannelMsg::Data { data } => out.extend_from_slice(&data),
                russh::ChannelMsg::ExtendedData { data, .. } => err.extend_from_slice(&data),
                russh::ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                russh::ChannelMsg::Failure => bail!("the agent does not take updates"),
                _ => {}
            }
        }
        if code != Some(0) {
            let why = String::from_utf8_lossy(&err).trim().to_string();
            bail!(
                "the agent refused it: {}",
                if why.is_empty() {
                    "no reason given"
                } else {
                    &why
                }
            );
        }
        serde_json::from_slice(&out).context("the agent's answer to update")
    }

    fn conn_id(&self, name: &str) -> Option<u64> {
        self.lock_live().get(&name.to_lowercase()).map(|l| l.conn)
    }

    /// The agent reported `version` on a tunnel other than `before`, the one up when it
    /// was asked.
    fn came_back(&self, name: &str, version: &str, before: Option<u64>) -> bool {
        let now = self.conn_id(name);
        now.is_some()
            && now != before
            && self
                .db()
                .get(name)
                .and_then(|a| a.version.as_deref().map(|v| v == version))
                == Some(true)
    }
}

/// A shell session on an agent. Read with `channel.wait()`, write with `channel.data(..)`,
/// resize with `channel.window_change(cols, rows, 0, 0)`. Dropping it ends the session.
pub struct AgentShell {
    pub ssh: client::Handle<PinnedKey>,
    pub channel: Channel<client::Msg>,
}

fn close(handle: Handle, why: &str) {
    let why = why.to_string();
    tokio::spawn(async move {
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            handle.disconnect(Disconnect::ByApplication, why, String::new()),
        )
        .await;
    });
}

fn check_hello(h: &Hello) -> anyhow::Result<()> {
    if h.version.len() > 64 || h.exports.len() > 256 {
        bail!("the report is too large");
    }
    for e in &h.exports {
        daemun_core::agents::validate_export_name(&e.name)?;
    }
    Ok(())
}

fn apply_hello(a: &mut Agent, h: &Hello) {
    a.version = Some(h.version.clone());
    a.exports = h.exports.clone();
    a.shell = h.shell;
    a.direct_sftp = h.direct_sftp;
    a.last_seen_unix = Some(now_unix());
}

/// Accepts only the key pinned at enrollment.
pub struct PinnedKey(PublicKey);

impl client::Handler for PinnedKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.key_data() == self.0.key_data(),
            PublicKeyOrCertificate::Certificate(_) => false,
        })
    }
}
