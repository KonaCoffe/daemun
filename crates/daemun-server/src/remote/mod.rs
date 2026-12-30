//! Remote shares (docs/DESIGN.md §16.6, §16.7): FTP/FTPS and SFTP servers relayed under a
//! mount point. One connection pool per share, made on first use and replaced when the share's
//! settings change.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use daemun_core::api::{Event, ShareHealth};
use daemun_core::shares::ShareKind;
use russh_sftp::protocol::FileAttributes;
use tokio::sync::broadcast;
use tracing::Instrument;

use crate::fs::{FsError, FsResult};

mod batch;
pub mod ftp;
pub mod health;
pub mod sftp;
pub mod tls;

/// One entry of a remote listing.
pub struct RemoteEntry {
    pub name: String,
    pub attrs: FileAttributes,
}

/// How a remote file is opened, from the SFTP open flags.
#[derive(Debug, Clone, Copy, Default)]
pub struct WriteOpen {
    pub read: bool,
    pub write: bool,
    pub append: bool,
    pub create: bool,
    pub truncate: bool,
    pub exclusive: bool,
}

#[derive(Clone)]
pub enum Pool {
    Ftp(Arc<ftp::Pool>),
    Sftp(Arc<sftp::Pool>),
}

enum FileKind {
    Ftp(Box<ftp::FtpFile>),
    Sftp(sftp::SftpFile),
}

/// An open remote file. Its log lines carry the share's name.
pub struct RemoteFile {
    kind: FileKind,
    span: tracing::Span,
}

/// Pools by share. A pool is dropped when its share's settings change (another fingerprint)
/// or the share goes away; its idle connections close with it.
pub struct Remotes {
    pools: Mutex<HashMap<String, (String, Pool)>>,
    /// This server's own host key (`SHA256:...`), so it never relays to itself.
    own_host_key: OnceLock<String>,
    /// Where state changes go (the web console's SSE).
    events: Option<broadcast::Sender<Event>>,
    /// Agent tunnels, for `agent` shares.
    agents: OnceLock<Arc<crate::agents::Hub>>,
}

impl Remotes {
    pub fn new(events: Option<broadcast::Sender<Event>>) -> Self {
        Self {
            pools: Mutex::default(),
            own_host_key: OnceLock::new(),
            events,
            agents: OnceLock::new(),
        }
    }

    pub fn set_agents(&self, hub: Arc<crate::agents::Hub>) {
        let _ = self.agents.set(hub);
    }

    fn agent_connector(&self, agent: &str) -> FsResult<sftp::Connector> {
        let hub = self
            .agents
            .get()
            .ok_or_else(|| FsError::Failure("agents are not available here".into()))?;
        Ok(sftp::Connector::Agent {
            hub: hub.clone(),
            agent: agent.to_string(),
        })
    }

    /// Connection state of a remote share; `idle` before its first use.
    pub fn health(&self, share: &str) -> ShareHealth {
        let pools = self.pools.lock().expect("pool lock poisoned");
        pools
            .get(&share.to_lowercase())
            .map(|(_, p)| p.health().snapshot())
            .unwrap_or_default()
    }

    /// One round of background checks (§20.2); each share's check runs on its own, so a
    /// slow server does not hold up the others.
    pub fn check_all(&self) {
        let pools: Vec<Pool> = self
            .pools
            .lock()
            .expect("pool lock poisoned")
            .values()
            .map(|(_, p)| p.clone())
            .collect();
        for pool in pools {
            tokio::spawn(async move {
                let health = pool.health().clone();
                health.exclusive(async || pool.check().await).await;
            });
        }
    }

    /// The certificate a share last refused.
    pub fn refused(&self, share: &str) -> Option<String> {
        let pools = self.pools.lock().expect("pool lock poisoned");
        match pools.get(&share.to_lowercase()) {
            Some((_, Pool::Ftp(p))) => p.refused_certificate(),
            _ => None,
        }
    }

    /// Certificates refused since the last call, by share.
    pub fn take_refused(&self) -> Vec<(String, String)> {
        let pools = self.pools.lock().expect("pool lock poisoned");
        pools
            .values()
            .filter_map(|(_, p)| match p {
                Pool::Ftp(p) => Some((p.health().share().to_string(), p.take_refused()?)),
                Pool::Sftp(_) => None,
            })
            .collect()
    }

    /// "Reconnect now" for a share: tries at once and reports the state it ends in.
    pub async fn reconnect(&self, share: &str, kind: &ShareKind, fingerprint: &str) -> ShareHealth {
        match self.pool(share, kind, fingerprint) {
            Ok(pool) => {
                let _ = pool.reconnect().await;
                pool.health().snapshot()
            }
            Err(e) => ShareHealth {
                state: daemun_core::api::HealthState::Failed,
                error: Some(e.to_string()),
                ..Default::default()
            },
        }
    }

    pub fn set_own_host_key(&self, fingerprint: String) {
        let _ = self.own_host_key.set(fingerprint);
    }

    pub fn own_host_key(&self) -> Option<&str> {
        self.own_host_key.get().map(String::as_str)
    }

    pub fn pool(&self, share: &str, kind: &ShareKind, fingerprint: &str) -> FsResult<Pool> {
        let key = share.to_lowercase();
        let mut pools = self.pools.lock().expect("pool lock poisoned");
        if let Some((fp, pool)) = pools.get(&key)
            && fp == fingerprint
        {
            return Ok(pool.clone());
        }
        let events = self.events.clone();
        let pool = match kind {
            ShareKind::Ftp(f) => {
                let health = health::Health::new(share, f.health_opts(), events);
                Pool::Ftp(Arc::new(ftp::Pool::new((**f).clone(), health)?))
            }
            ShareKind::Sftp(f) => Pool::Sftp(Arc::new(sftp::Pool::new(
                (**f).clone(),
                sftp::Connector::Tcp,
                self.own_host_key().map(str::to_string),
                health::Health::new(share, f.health_opts(), events),
            ))),
            ShareKind::Agent(a) => Pool::Sftp(Arc::new(sftp::Pool::new(
                a.as_sftp(),
                self.agent_connector(&a.agent)?,
                None,
                health::Health::new(share, a.health_opts(), events),
            ))),
            ShareKind::Local { .. } => return Err(FsError::Failure("not a remote share".into())),
        };
        pools.insert(key, (fingerprint.to_string(), pool.clone()));
        Ok(pool)
    }

    /// Forgets pools of shares that no longer exist or changed.
    pub fn retain(&self, live: &HashMap<String, String>) {
        let mut pools = self.pools.lock().expect("pool lock poisoned");
        pools.retain(|name, (fp, _)| live.get(name) == Some(fp));
    }
}

impl Pool {
    pub fn health(&self) -> &Arc<health::Health> {
        match self {
            Pool::Ftp(p) => p.health(),
            Pool::Sftp(p) => p.health(),
        }
    }

    async fn check(&self) {
        match self {
            Pool::Ftp(p) => p.check().instrument(self.span()).await,
            Pool::Sftp(p) => p.check().instrument(self.span()).await,
        }
    }

    async fn reconnect(&self) -> FsResult<()> {
        match self {
            Pool::Ftp(p) => p.reconnect().instrument(self.span()).await,
            Pool::Sftp(p) => p.reconnect().instrument(self.span()).await,
        }
    }

    pub async fn stat(&self, path: &str) -> FsResult<FileAttributes> {
        let span = self.span();
        async move {
            match self {
                Pool::Ftp(p) => p.stat(path).await,
                Pool::Sftp(p) => p.stat(path).await,
            }
        }
        .instrument(span)
        .await
    }

    pub async fn list(&self, path: &str) -> FsResult<Vec<RemoteEntry>> {
        let span = self.span();
        async move {
            match self {
                Pool::Ftp(p) => p.list(path).await,
                Pool::Sftp(p) => p.list(path).await,
            }
        }
        .instrument(span)
        .await
    }

    pub async fn mkdir(&self, path: &str) -> FsResult<()> {
        let span = self.span();
        async move {
            match self {
                Pool::Ftp(p) => p.mkdir(path).await,
                Pool::Sftp(p) => p.mkdir(path).await,
            }
        }
        .instrument(span)
        .await
    }

    pub async fn remove(&self, path: &str, dir: bool) -> FsResult<()> {
        let span = self.span();
        async move {
            match self {
                Pool::Ftp(p) => p.remove(path, dir).await,
                Pool::Sftp(p) => p.remove(path, dir).await,
            }
        }
        .instrument(span)
        .await
    }

    pub async fn rename(&self, from: &str, to: &str) -> FsResult<()> {
        let span = self.span();
        async move {
            match self {
                Pool::Ftp(p) => p.rename(from, to).await,
                Pool::Sftp(p) => p.rename(from, to).await,
            }
        }
        .instrument(span)
        .await
    }

    /// Size and times. FTP can only set times (and only with `MFMT`); anything it cannot do
    /// that a client would not miss is skipped quietly.
    pub async fn set_attrs(&self, path: &str, attrs: &FileAttributes) -> FsResult<()> {
        let span = self.span();
        async move {
            match self {
                Pool::Ftp(p) => p.set_attrs(path, attrs).await,
                Pool::Sftp(p) => p.set_attrs(path, attrs).await,
            }
        }
        .instrument(span)
        .await
    }

    pub async fn open(&self, path: &str, how: WriteOpen) -> FsResult<RemoteFile> {
        let span = self.span();
        let kind = async move {
            match self {
                Pool::Ftp(p) => p.open(path, how).await.map(|f| FileKind::Ftp(Box::new(f))),
                Pool::Sftp(p) => p.open(path, how).await.map(FileKind::Sftp),
            }
        }
        .instrument(span.clone())
        .await?;
        Ok(RemoteFile { kind, span })
    }

    /// Log lines of this share's work carry its name (`share=`), for the live log filter.
    fn span(&self) -> tracing::Span {
        tracing::info_span!("remote", share = %self.health().share())
    }
}

impl RemoteFile {
    /// Up to `len` bytes at `offset`; empty at the end of the file.
    pub async fn read(&mut self, offset: u64, len: u32) -> FsResult<Vec<u8>> {
        let span = self.span.clone();
        match &mut self.kind {
            FileKind::Ftp(f) => f.read(offset, len).instrument(span).await,
            FileKind::Sftp(f) => f.read(offset, len).instrument(span).await,
        }
    }

    pub async fn write(&mut self, offset: u64, data: Vec<u8>) -> FsResult<()> {
        let span = self.span.clone();
        match &mut self.kind {
            FileKind::Ftp(f) => f.write(offset, data).instrument(span).await,
            FileKind::Sftp(f) => f.write(offset, data).instrument(span).await,
        }
    }

    pub async fn fstat(&mut self) -> FsResult<FileAttributes> {
        let span = self.span.clone();
        match &mut self.kind {
            FileKind::Ftp(f) => f.fstat().instrument(span).await,
            FileKind::Sftp(f) => f.fstat().instrument(span).await,
        }
    }

    pub async fn set_attrs(&mut self, attrs: &FileAttributes) -> FsResult<()> {
        let span = self.span.clone();
        match &mut self.kind {
            FileKind::Ftp(f) => f.set_attrs(attrs).instrument(span).await,
            FileKind::Sftp(f) => f.set_attrs(attrs).instrument(span).await,
        }
    }

    /// Finishes the transfer. For uploads this is where the remote server's final answer
    /// arrives, so a failed upload fails here.
    pub async fn close(self) -> FsResult<()> {
        match self.kind {
            FileKind::Ftp(f) => (*f).close().instrument(self.span).await,
            FileKind::Sftp(f) => f.close().instrument(self.span).await,
        }
    }
}

/// What `share test` found for a remote share, the host key an SFTP server offered, and the
/// certificate of an FTPS server when it was refused.
pub struct TestOutcome {
    pub steps: Vec<(&'static str, Result<(), String>)>,
    pub host_key: Option<String>,
    pub certificate: Option<String>,
}

/// Whether an FTP share can connect and log in as `kind` says, on a pool of its own.
pub async fn connects(kind: &ShareKind) -> FsResult<()> {
    let ShareKind::Ftp(f) = kind else {
        return Err(FsError::Failure("not an FTP share".into()));
    };
    let health = health::Health::new("share test", f.health_opts(), None);
    let pool = Arc::new(ftp::Pool::new((**f).clone(), health)?);
    pool.lease().await.map(drop)
}

/// `share test` for a remote share: connect and log in, list its folder, and write and
/// remove a probe file. Uses a pool of its own, so it always tries the saved settings.
pub async fn test(remotes: &Remotes, kind: &ShareKind) -> TestOutcome {
    let own_host_key = remotes.own_host_key();
    let mut steps = Vec::new();
    let mut host_key = None;
    let mut certificate = None;
    let (pool, root) = match kind {
        ShareKind::Ftp(f) => {
            let health = health::Health::new("share test", f.health_opts(), None);
            let pool = match ftp::Pool::new((**f).clone(), health) {
                Ok(p) => Arc::new(p),
                Err(e) => {
                    steps.push(("settings", Err(e.to_string())));
                    return TestOutcome {
                        steps,
                        host_key,
                        certificate,
                    };
                }
            };
            let connected = pool.lease().await.map(drop).map_err(|e| e.to_string());
            if let Err(e) = connected {
                certificate = pool.refused_certificate();
                let step = if certificate.is_some() {
                    "certificate"
                } else {
                    "connect"
                };
                steps.push((step, Err(e)));
                return TestOutcome {
                    steps,
                    host_key,
                    certificate,
                };
            }
            steps.push(("connect", Ok(())));
            (Pool::Ftp(pool), f.root.clone())
        }
        ShareKind::Sftp(f) => {
            let probe = sftp::Pool::probe(f, own_host_key).await;
            host_key = probe.fingerprint.clone();
            let key_step = match (&f.host_key, &probe.fingerprint) {
                (_, None) => Err(probe
                    .result
                    .as_ref()
                    .err()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "the server showed no host key".into())),
                (_, Some(fp)) if own_host_key == Some(fp.as_str()) => {
                    Err("the remote server is this Daemun server itself".into())
                }
                (None, Some(fp)) => Err(format!(
                    "not trusted yet: the server offered {fp}. Check it with the server's administrator, then trust it"
                )),
                (Some(trusted), Some(fp)) if trusted != fp => Err(format!(
                    "changed: trusted {trusted}, the server offered {fp}. Nothing was sent"
                )),
                _ => Ok(()),
            };
            let ok = key_step.is_ok();
            steps.push(("host key", key_step));
            if !ok {
                return TestOutcome {
                    steps,
                    host_key,
                    certificate,
                };
            }
            let login = probe.result.map_err(|e| e.to_string());
            let ok = login.is_ok();
            steps.push(("login", login));
            if !ok {
                return TestOutcome {
                    steps,
                    host_key,
                    certificate,
                };
            }
            let pool = Arc::new(sftp::Pool::new(
                (**f).clone(),
                sftp::Connector::Tcp,
                own_host_key.map(str::to_string),
                health::Health::new("share test", f.health_opts(), None),
            ));
            (Pool::Sftp(pool), f.root.clone())
        }
        ShareKind::Agent(a) => {
            let connector = match remotes.agent_connector(&a.agent) {
                Ok(c) => c,
                Err(e) => {
                    steps.push(("settings", Err(e.to_string())));
                    return TestOutcome {
                        steps,
                        host_key,
                        certificate,
                    };
                }
            };
            let pool = Arc::new(sftp::Pool::new(
                a.as_sftp(),
                connector,
                None,
                health::Health::new("share test", a.health_opts(), None),
            ));
            let connected = pool.stat("/").await.map(drop).map_err(|e| e.to_string());
            let ok = connected.is_ok();
            steps.push(("connect", connected));
            if !ok {
                return TestOutcome {
                    steps,
                    host_key,
                    certificate,
                };
            }
            (Pool::Sftp(pool), a.base())
        }
        ShareKind::Local { .. } => {
            steps.push(("settings", Err("not a remote share".into())));
            return TestOutcome {
                steps,
                host_key,
                certificate,
            };
        }
    };
    let listed = pool.list(&root).await.map(drop).map_err(|e| match e {
        FsError::NotFound => format!("the server has no folder '{root}'"),
        e => e.to_string(),
    });
    let ok = listed.is_ok();
    steps.push(("list", listed));
    if ok {
        let probe = join(&root, &[format!(".daemun-test-{}", std::process::id())]);
        let written = async {
            let mut f = pool
                .open(
                    &probe,
                    WriteOpen {
                        write: true,
                        create: true,
                        truncate: true,
                        ..Default::default()
                    },
                )
                .await?;
            f.write(0, b"daemun".to_vec()).await?;
            f.close().await?;
            pool.remove(&probe, false).await
        }
        .await
        .map_err(|e| e.to_string());
        steps.push(("write", written));
    }
    TestOutcome {
        steps,
        host_key,
        certificate,
    }
}

/// Joins a remote base (`/out/alice`) and the components below the mount.
pub fn join(base: &str, rel: &[String]) -> String {
    let mut p = base.trim_end_matches('/').to_string();
    for c in rel {
        p.push('/');
        p.push_str(c);
    }
    if p.is_empty() { "/".into() } else { p }
}

pub fn parent(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => path[..i].to_string(),
    }
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub(crate) fn dir_attrs(mtime: Option<u32>) -> FileAttributes {
    FileAttributes {
        size: Some(0),
        permissions: Some(0o040755),
        mtime,
        atime: mtime,
        ..FileAttributes::empty()
    }
}

pub(crate) fn file_attrs(size: u64, mtime: Option<u32>) -> FileAttributes {
    FileAttributes {
        size: Some(size),
        permissions: Some(0o100644),
        mtime,
        atime: mtime,
        ..FileAttributes::empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(join("/", &[]), "/");
        assert_eq!(join("/out/", &["a".into(), "b".into()]), "/out/a/b");
        assert_eq!(parent("/out/a"), "/out");
        assert_eq!(parent("/a"), "/");
        assert_eq!(file_name("/out/a.txt"), "a.txt");
    }
}
