//! SFTP relay (docs/DESIGN.md §16.7). The remote host key must match the trusted fingerprint
//! before anything is sent; one SFTP session per SSH connection carries every request, since
//! SFTP numbers its requests and can run many at once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daemun_core::remote::{RenameMode, SftpAuth, SftpShare};
use russh::client;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::RawSftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode};

use super::{RemoteEntry, WriteOpen};
use crate::fs::{FsError, FsResult};

const REQUEST_TIMEOUT_SECS: u64 = 60;

/// Accepts the server only if its key is the trusted one, and remembers what it offered.
struct Checker {
    expected: Option<String>,
    own: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Checker {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(HashAlg::Sha256),
        }
        .to_string();
        *self.seen.lock().expect("seen lock") = Some(fp.clone());
        Ok(self.expected.as_deref() == Some(fp.as_str()) && self.own.as_deref() != Some(&fp))
    }
}

/// How the pool reaches the server (§19): over TCP, or through an agent's tunnel.
#[derive(Clone)]
pub enum Connector {
    Tcp,
    /// Logs in to the agent's own server as Daemun (`none`, the tunnel being the proof),
    /// checking the host key pinned at enrollment.
    Agent {
        hub: Arc<crate::agents::Hub>,
        agent: String,
    },
}

struct Conn {
    link: Link,
    sftp: RawSftpSession,
    posix_rename: bool,
}

/// What carries a connection's SFTP.
enum Link {
    Ssh(client::Handle<Checker>),
    /// An agent's tunnel channel with SFTP straight on it (§18.1), alive as long as the
    /// tunnel connection it was opened on.
    AgentSftp {
        hub: Arc<crate::agents::Hub>,
        agent: String,
        conn: u64,
    },
}

impl Conn {
    fn is_closed(&self) -> bool {
        match &self.link {
            Link::Ssh(h) => h.is_closed(),
            Link::AgentSftp { hub, agent, conn } => hub.live_conn(agent) != Some(*conn),
        }
    }
}

pub struct Pool {
    cfg: SftpShare,
    connector: Connector,
    own_host_key: Option<String>,
    slots: tokio::sync::Mutex<Vec<Option<Arc<Conn>>>>,
    next: AtomicUsize,
    health: Arc<super::health::Health>,
}

/// What a connection attempt learned: the key the server showed, even when it was refused.
pub struct Probe {
    pub fingerprint: Option<String>,
    pub result: FsResult<()>,
}

fn map_err(e: SftpError) -> FsError {
    match e {
        SftpError::Status(s) => match s.status_code {
            StatusCode::NoSuchFile => FsError::NotFound,
            StatusCode::PermissionDenied => {
                FsError::Denied(format!("remote server: {}", s.error_message))
            }
            _ => FsError::Failure(format!("remote server: {}", s.error_message)),
        },
        other => FsError::Failure(format!("remote server: {other}")),
    }
}

/// Errors after which the session cannot be trusted any more.
fn is_broken(e: &SftpError) -> bool {
    !matches!(e, SftpError::Status(_))
}

impl Pool {
    pub fn new(
        cfg: SftpShare,
        connector: Connector,
        own_host_key: Option<String>,
        health: Arc<super::health::Health>,
    ) -> Self {
        let n = cfg.max_connections.max(1) as usize;
        Self {
            cfg,
            connector,
            own_host_key,
            slots: tokio::sync::Mutex::new(vec![None; n]),
            next: AtomicUsize::new(0),
            health,
        }
    }

    pub fn health(&self) -> &Arc<super::health::Health> {
        &self.health
    }

    /// Background check (§20.2): reconnects a failed share when its wait is over, and
    /// asks open connections for the root's attributes. Never opens one just to check.
    pub async fn check(&self) {
        if self.health.retry_due() {
            let _ = self.conn().await;
            return;
        }
        if !self.health.take_probe() {
            return;
        }
        let open: Vec<(usize, Arc<Conn>)> = self
            .slots
            .lock()
            .await
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.clone().map(|c| (i, c)))
            .collect();
        if open.is_empty() {
            return;
        }
        let limit: Duration = self.cfg.connect_timeout.into();
        let mut answered = false;
        for (i, c) in open {
            let alive = !c.is_closed()
                && matches!(
                    tokio::time::timeout(limit, c.sftp.stat(".")).await,
                    Ok(Ok(_)) | Ok(Err(SftpError::Status(_)))
                );
            if alive {
                answered = true;
            } else {
                self.drop_conn(i).await;
            }
        }
        if answered {
            self.health.probed();
        } else {
            tracing::debug!(share = %self.health.share(), "open connections did not answer; reconnecting");
            let _ = self.conn().await;
        }
    }

    /// "Reconnect now": closes every connection and tries at once.
    pub async fn reconnect(&self) -> FsResult<()> {
        self.slots.lock().await.iter_mut().for_each(|s| *s = None);
        self.health.reset();
        self.conn().await.map(drop)
    }

    /// Connects once and logs in, reporting the server's key whatever happens. For
    /// `share test` and `share trust`.
    pub async fn probe(cfg: &SftpShare, own_host_key: Option<&str>) -> Probe {
        let seen = Arc::new(Mutex::new(None));
        let result = Self::open_conn(cfg, own_host_key, seen.clone())
            .await
            .map(|_| ());
        Probe {
            fingerprint: seen.lock().expect("seen lock").clone(),
            result,
        }
    }

    async fn open_conn(
        cfg: &SftpShare,
        own: Option<&str>,
        seen: Arc<Mutex<Option<String>>>,
    ) -> FsResult<Conn> {
        let Some(expected) = cfg.host_key.clone() else {
            // Connect anyway (the checker refuses), so the caller learns the key to trust.
            let _ = Self::handshake(cfg, None, own, seen.clone()).await;
            return Err(FsError::Denied(
                "the remote host key is not trusted yet: check it with `daemun share test` and confirm it with `daemun share trust`".into(),
            ));
        };
        if own == Some(expected.as_str()) {
            return Err(FsError::Denied(
                "the remote server is this Daemun server itself".into(),
            ));
        }
        let mut ssh = Self::handshake(cfg, Some(expected.clone()), own, seen.clone()).await
            .map_err(|e| {
                let got = seen.lock().expect("seen lock").clone();
                match got {
                    Some(fp) if own == Some(fp.as_str()) => FsError::Denied(
                        "the remote server is this Daemun server itself".into(),
                    ),
                    Some(fp) if fp != expected => {
                        tracing::warn!(target: "audit", op = "share-host-key-changed", host = %cfg.host, expected = %expected, offered = %fp);
                        FsError::Denied(format!(
                            "the remote host key changed: trusted {expected}, offered {fp}. Nothing was sent; if the change is expected, trust the new key"
                        ))
                    }
                    _ => e,
                }
            })?;
        let user = cfg.user.clone();
        let mut accepted = false;
        if matches!(cfg.auth, SftpAuth::Key | SftpAuth::KeyAndPassword) {
            let text = cfg
                .key
                .as_ref()
                .ok_or_else(|| FsError::Failure("auth uses a key, but no key is set".into()))?
                .reveal()
                .map_err(|e| FsError::Failure(e.to_string()))?;
            let pass = cfg
                .key_passphrase
                .as_ref()
                .map(|p| p.reveal())
                .transpose()
                .map_err(|e| FsError::Failure(e.to_string()))?;
            let key = russh::keys::decode_secret_key(&text, pass.as_deref())
                .map_err(|e| FsError::Failure(format!("the private key cannot be read: {e}")))?;
            let hash = ssh.best_supported_rsa_hash().await.ok().flatten().flatten();
            let res = ssh
                .authenticate_publickey(
                    user.clone(),
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await
                .map_err(|e| FsError::Failure(format!("login: {e}")))?;
            accepted = res.success();
        }
        if matches!(cfg.auth, SftpAuth::Password | SftpAuth::KeyAndPassword) && !accepted {
            let pw = cfg
                .password
                .as_ref()
                .map(|p| p.reveal())
                .transpose()
                .map_err(|e| FsError::Failure(e.to_string()))?
                .unwrap_or_default();
            accepted = ssh
                .authenticate_password(user, pw)
                .await
                .map_err(|e| FsError::Failure(format!("login: {e}")))?
                .success();
        }
        if !accepted {
            return Err(FsError::Denied(
                "login: the remote server refused the account".into(),
            ));
        }
        Self::start_sftp(cfg, ssh).await
    }

    /// Through the agent's tunnel: pinned host key, `none` login as Daemun.
    async fn open_agent_conn(
        cfg: &SftpShare,
        hub: &Arc<crate::agents::Hub>,
        agent: &str,
    ) -> FsResult<Conn> {
        use daemun_core::agents::{Grant, SERVICE_IDENTITY};
        // An agent that serves SFTP on the channel itself: no second SSH inside the tunnel,
        // which already encrypts and authenticates both ends (§18.1).
        if hub.db().get(agent).is_some_and(|a| a.direct_sftp) {
            let (conn, channel) = hub
                .open_sftp(agent)
                .await
                .map_err(|e| FsError::Failure(format!("{e:#}")))?;
            let link = Link::AgentSftp {
                hub: hub.clone(),
                agent: agent.to_string(),
                conn,
            };
            return Self::sftp_on(cfg, channel, link).await;
        }
        let expected = hub
            .db()
            .get(agent)
            .and_then(|a| {
                a.host_key
                    .as_deref()
                    .and_then(crate::agents::key_fingerprint)
            })
            .ok_or_else(|| FsError::Failure(format!("agent '{agent}' is not enrolled")))?;
        let channel = hub
            .open(agent, SERVICE_IDENTITY, Grant::service())
            .await
            .map_err(|e| FsError::Failure(format!("{e:#}")))?;
        let config = Arc::new(client::Config {
            inactivity_timeout: None,
            preferred: crate::ALGORITHMS,
            ..Default::default()
        });
        let checker = Checker {
            expected: Some(expected),
            own: None,
            seen: Arc::new(Mutex::new(None)),
        };
        let limit: Duration = cfg.connect_timeout.into();
        let mut ssh = tokio::time::timeout(
            limit,
            client::connect_stream(config, channel.into_stream(), checker),
        )
        .await
        .map_err(|_| FsError::Failure(format!("agent '{agent}': no answer in time")))?
        .map_err(|e| FsError::Failure(format!("agent '{agent}': {e}")))?;
        let ok = ssh
            .authenticate_none(SERVICE_IDENTITY)
            .await
            .map_err(|e| FsError::Failure(format!("agent '{agent}': login: {e}")))?
            .success();
        if !ok {
            return Err(FsError::Failure(format!(
                "agent '{agent}' refused Daemun's login"
            )));
        }
        Self::start_sftp(cfg, ssh).await
    }

    async fn start_sftp(cfg: &SftpShare, ssh: client::Handle<Checker>) -> FsResult<Conn> {
        let channel = ssh
            .channel_open_session()
            .await
            .map_err(|e| FsError::Failure(format!("opening a channel: {e}")))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| FsError::Failure(format!("starting SFTP: {e}")))?;
        Self::sftp_on(cfg, channel, Link::Ssh(ssh)).await
    }

    /// Starts SFTP on `channel`.
    async fn sftp_on<C>(cfg: &SftpShare, channel: russh::Channel<C>, link: Link) -> FsResult<Conn>
    where
        C: From<(russh::ChannelId, russh::ChannelMsg)> + Send + Sync + 'static,
    {
        let sftp = RawSftpSession::new(channel.into_stream());
        sftp.set_timeout(REQUEST_TIMEOUT_SECS);
        let version = sftp
            .init()
            .await
            .map_err(|e| FsError::Failure(format!("starting SFTP: {e}")))?;
        let posix_rename = match cfg.rename {
            RenameMode::Posix => true,
            RenameMode::Plain => false,
            RenameMode::Auto => version.extensions.contains_key("posix-rename@openssh.com"),
        };
        Ok(Conn {
            link,
            sftp,
            posix_rename,
        })
    }

    async fn handshake(
        cfg: &SftpShare,
        expected: Option<String>,
        own: Option<&str>,
        seen: Arc<Mutex<Option<String>>>,
    ) -> FsResult<client::Handle<Checker>> {
        let keepalive: Duration = cfg.keepalive.into();
        let config = Arc::new(client::Config {
            keepalive_interval: (!keepalive.is_zero()).then_some(keepalive),
            inactivity_timeout: None,
            preferred: crate::ALGORITHMS,
            ..Default::default()
        });
        let checker = Checker {
            expected,
            own: own.map(str::to_string),
            seen,
        };
        let limit: Duration = cfg.connect_timeout.into();
        tokio::time::timeout(
            limit,
            client::connect(config, (cfg.host.as_str(), cfg.port), checker),
        )
        .await
        .map_err(|_| FsError::Failure(format!("connection to {}: timed out", cfg.host)))?
        .map_err(|e| FsError::Failure(format!("connection to {}: {e}", cfg.host)))
    }

    async fn conn(&self) -> FsResult<(usize, Arc<Conn>)> {
        // Before waiting on the slots: a share that is down fails at once.
        let ticket = self.health.enter()?;
        let mut slots = self.slots.lock().await;
        let i = self.next.fetch_add(1, Ordering::Relaxed) % slots.len();
        if let Some(c) = &slots[i]
            && !c.is_closed()
        {
            ticket.ok();
            return Ok((i, c.clone()));
        }
        // Queued behind an operation that found the server down: fail now, not after retries.
        let ticket = ticket.recheck()?;
        // After a failure, one attempt: the wait between tries is the health's.
        let retries = if ticket.single() { 0 } else { self.cfg.retries };
        let mut delay: Duration = self.cfg.retry_delay.into();
        let mut tries = 0;
        let conn = loop {
            let seen = Arc::new(Mutex::new(None));
            // One deadline for the whole login: past the handshake, authentication and
            // starting SFTP have no timeout of their own.
            let limit: Duration = self.cfg.connect_timeout.into();
            let attempt = async {
                match &self.connector {
                    Connector::Tcp => {
                        Self::open_conn(&self.cfg, self.own_host_key.as_deref(), seen).await
                    }
                    Connector::Agent { hub, agent } => {
                        Self::open_agent_conn(&self.cfg, hub, agent).await
                    }
                }
            };
            let opened = tokio::time::timeout(
                limit * 2 + Duration::from_secs(REQUEST_TIMEOUT_SECS),
                attempt,
            )
            .await
            .unwrap_or_else(|_| {
                Err(FsError::Failure(format!(
                    "connection to {}: no answer in time",
                    self.cfg.host
                )))
            });
            match opened {
                Ok(c) => {
                    ticket.ok();
                    break Arc::new(c);
                }
                Err(e @ FsError::Denied(_)) => {
                    ticket.fail(&e);
                    return Err(e);
                }
                Err(e) if tries >= retries => {
                    ticket.fail(&e);
                    return Err(e);
                }
                Err(e) => {
                    tracing::debug!(error = %e, host = %self.cfg.host, "sftp connect failed; retrying");
                    tries += 1;
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
            }
        };
        slots[i] = Some(conn.clone());
        Ok((i, conn))
    }

    async fn drop_conn(&self, i: usize) {
        self.slots.lock().await[i] = None;
    }

    /// Runs one request, dropping the connection if the request broke it.
    async fn call<T>(&self, f: impl AsyncFnOnce(&Conn) -> Result<T, SftpError>) -> FsResult<T> {
        let (i, conn) = self.conn().await?;
        match f(&conn).await {
            Ok(v) => Ok(v),
            Err(e) => {
                if is_broken(&e) {
                    self.drop_conn(i).await;
                }
                Err(map_err(e))
            }
        }
    }

    pub async fn stat(&self, path: &str) -> FsResult<FileAttributes> {
        let p = path.to_string();
        self.call(async |c| c.sftp.stat(p).await)
            .await
            .map(|a| clean(a.attrs))
    }

    pub async fn list(&self, path: &str) -> FsResult<Vec<RemoteEntry>> {
        let p = path.to_string();
        let entries = self
            .call(async |c| {
                let handle = c.sftp.opendir(p).await?.handle;
                let mut out = Vec::new();
                loop {
                    match c.sftp.readdir(handle.clone()).await {
                        Ok(name) => {
                            for f in name.files {
                                let n = f.filename.to_string();
                                if n == "." || n == ".." || n.contains('/') {
                                    continue;
                                }
                                out.push(RemoteEntry {
                                    name: n,
                                    attrs: clean(f.attrs),
                                });
                            }
                        }
                        Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => break,
                        Err(e) => {
                            let _ = c.sftp.close(handle.clone()).await;
                            return Err(e);
                        }
                    }
                }
                let _ = c.sftp.close(handle.clone()).await;
                Ok(out)
            })
            .await?;
        // A link shows as what it points to: links on the remote server cannot be read
        // through the relay.
        let mut out = Vec::with_capacity(entries.len());
        for mut e in entries {
            if e.attrs
                .permissions
                .is_some_and(|p| p & 0o170000 == 0o120000)
            {
                let target = super::join(path, std::slice::from_ref(&e.name));
                e.attrs = match self.stat(&target).await {
                    Ok(a) => a,
                    Err(_) => super::file_attrs(e.attrs.size.unwrap_or(0), e.attrs.mtime),
                };
            }
            out.push(e);
        }
        Ok(out)
    }

    pub async fn mkdir(&self, path: &str) -> FsResult<()> {
        let p = path.to_string();
        self.call(async |c| c.sftp.mkdir(p, FileAttributes::empty()).await)
            .await
            .map(|_| ())
    }

    pub async fn remove(&self, path: &str, dir: bool) -> FsResult<()> {
        let p = path.to_string();
        if dir {
            self.call(async |c| c.sftp.rmdir(p).await).await.map(|_| ())
        } else {
            self.call(async |c| c.sftp.remove(p).await)
                .await
                .map(|_| ())
        }
    }

    pub async fn rename(&self, from: &str, to: &str) -> FsResult<()> {
        let (a, b) = (from.to_string(), to.to_string());
        self.call(async |c| {
            if c.posix_rename {
                c.sftp.posix_rename(a, b).await
            } else {
                c.sftp.rename(a, b).await
            }
        })
        .await
        .map(|_| ())
    }

    pub async fn set_attrs(&self, path: &str, a: &FileAttributes) -> FsResult<()> {
        let Some(attrs) = settable(a, self.cfg.preserve_mtime) else {
            return Ok(());
        };
        let p = path.to_string();
        self.call(async |c| c.sftp.setstat(p, attrs).await)
            .await
            .map(|_| ())
    }

    pub async fn open(self: &Arc<Self>, path: &str, how: WriteOpen) -> FsResult<SftpFile> {
        let mut flags = OpenFlags::empty();
        for (on, f) in [
            (how.read, OpenFlags::READ),
            (how.write, OpenFlags::WRITE),
            (how.append, OpenFlags::APPEND),
            (how.create, OpenFlags::CREATE),
            (how.truncate, OpenFlags::TRUNCATE),
            (how.exclusive, OpenFlags::EXCLUDE),
        ] {
            if on {
                flags |= f;
            }
        }
        let (i, conn) = self.conn().await?;
        match conn
            .sftp
            .open(path.to_string(), flags, FileAttributes::empty())
            .await
        {
            Ok(h) => Ok(SftpFile {
                pool: self.clone(),
                slot: i,
                conn,
                handle: h.handle,
            }),
            Err(e) => {
                if is_broken(&e) {
                    self.drop_conn(i).await;
                }
                Err(map_err(e))
            }
        }
    }
}

/// Only what a client sees: size, type and permission bits, and times. Remote owners mean
/// nothing here.
fn clean(a: FileAttributes) -> FileAttributes {
    FileAttributes {
        size: a.size,
        permissions: a.permissions,
        atime: a.atime,
        mtime: a.mtime,
        ..FileAttributes::empty()
    }
}

/// Size and times only; owners and permission bits are not passed on.
fn settable(a: &FileAttributes, times: bool) -> Option<FileAttributes> {
    let out = FileAttributes {
        size: a.size,
        atime: if times { a.atime.or(a.mtime) } else { None },
        mtime: if times { a.mtime } else { None },
        ..FileAttributes::empty()
    };
    (out.size.is_some() || out.mtime.is_some()).then_some(out)
}

pub struct SftpFile {
    pool: Arc<Pool>,
    slot: usize,
    conn: Arc<Conn>,
    handle: SftpHandle,
}

impl SftpFile {
    async fn check<T>(&self, r: Result<T, SftpError>) -> FsResult<T> {
        match r {
            Ok(v) => Ok(v),
            Err(e) => {
                if is_broken(&e) {
                    self.pool.drop_conn(self.slot).await;
                }
                Err(map_err(e))
            }
        }
    }

    pub async fn read(&mut self, offset: u64, len: u32) -> FsResult<Vec<u8>> {
        match self.conn.sftp.read(self.handle.clone(), offset, len).await {
            Ok(d) => Ok(d.data),
            Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => Ok(Vec::new()),
            Err(e) => self.check(Err(e)).await,
        }
    }

    pub async fn write(&mut self, offset: u64, data: Vec<u8>) -> FsResult<()> {
        let r = self
            .conn
            .sftp
            .write(self.handle.clone(), offset, data)
            .await;
        self.check(r).await.map(|_| ())
    }

    pub async fn fstat(&mut self) -> FsResult<FileAttributes> {
        let r = self.conn.sftp.fstat(self.handle.clone()).await;
        self.check(r).await.map(|a| clean(a.attrs))
    }

    pub async fn set_attrs(&mut self, a: &FileAttributes) -> FsResult<()> {
        let Some(attrs) = settable(a, self.pool.cfg.preserve_mtime) else {
            return Ok(());
        };
        let r = self.conn.sftp.fsetstat(self.handle.clone(), attrs).await;
        self.check(r).await.map(|_| ())
    }

    pub async fn close(self) -> FsResult<()> {
        let r = self.conn.sftp.close(self.handle.clone()).await;
        self.check(r).await.map(|_| ())
    }
}
