//! FTP and FTPS relay (docs/DESIGN.md §16.6).
//!
//! A pool of logged-in control connections per share. Each operation borrows one; an open file
//! keeps its connection until it is closed, since FTP runs one transfer per connection.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use daemun_core::remote::{
    AutoOnOff, FtpShare, FtpTls, ListCmd, ListFormat, PassiveCmd, PassiveHost, TransferType,
};
use russh_sftp::protocol::FileAttributes;
use suppaftp::list::{File as ListFile, ListParser};
use suppaftp::tokio::{
    AsyncRustlsConnector, AsyncRustlsFtpStream, AsyncRustlsStream, TransferStream,
};
use suppaftp::types::{Features, FileType};
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::client::Resumption;

use super::batch::{Batch, Batches};
use super::{RemoteEntry, WriteOpen, dir_attrs, file_attrs, parent};
use crate::fs::{FsError, FsResult};

type Ftp = AsyncRustlsFtpStream;
type Transfer = TransferStream<AsyncRustlsStream>;

/// Out-of-order writes held back until the gap before them is filled.
const REORDER_LIMIT: usize = 8 << 20;

/// File names in the share's encoding. Names that cannot be written in it are refused;
/// names that cannot be read from it come back with U+FFFD and are hidden from listings.
#[derive(Debug)]
struct NameEncoding(&'static encoding_rs::Encoding);

impl suppaftp::Encoding for NameEncoding {
    fn decode(&self, bytes: &[u8]) -> String {
        self.0.decode_without_bom_handling(bytes).0.into_owned()
    }

    fn encode(&self, text: &str) -> io::Result<Vec<u8>> {
        let (bytes, _, unmappable) = self.0.encode(text);
        if unmappable {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the name cannot be written in {}", self.0.name()),
            ));
        }
        Ok(bytes.into_owned())
    }
}

fn encoding_for(label: &str) -> FsResult<&'static encoding_rs::Encoding> {
    let label = if label.eq_ignore_ascii_case("cp949") {
        "windows-949"
    } else {
        label
    };
    encoding_rs::Encoding::for_label(label.as_bytes())
        .ok_or_else(|| FsError::Failure(format!("unknown encoding '{label}'")))
}

/// Turns an FTP failure into what the SFTP client should see. `broken` is set when the
/// connection itself can no longer be trusted.
fn map_err(e: FtpError, broken: &mut bool) -> FsError {
    match e {
        FtpError::UnexpectedResponse(r) => {
            let text = String::from_utf8_lossy(&r.body).trim().to_string();
            match r.status.code() {
                550 if text.to_lowercase().contains("denied")
                    || text.to_lowercase().contains("permission") =>
                {
                    FsError::Denied(format!("remote server: {text}"))
                }
                550 | 450 => FsError::NotFound,
                530 | 532 => FsError::Denied(format!("remote server: {text}")),
                553 => FsError::InvalidName,
                552 => FsError::Failure(format!("remote server is full: {text}")),
                421 => {
                    *broken = true;
                    FsError::Failure(format!("remote server: {text}"))
                }
                _ => FsError::Failure(format!("remote server: {text}")),
            }
        }
        FtpError::ConnectionError(e) if e.kind() == io::ErrorKind::InvalidInput => {
            // Our encoder refused the name before anything was sent.
            FsError::InvalidName
        }
        other => {
            *broken = true;
            FsError::Failure(format!("remote server: {other}"))
        }
    }
}

/// The most a listing may hold. The remote server decides how much it sends, and all of it is
/// held in memory, so past this the listing fails instead.
const MAX_LISTING_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LISTING_LINES: usize = 500_000;

/// Runs `cmd` (`LIST …` or `MLSD …`) and reads its non-empty lines, decoded in `encoding`, up
/// to the limits above. Past them the data connection is dropped mid-transfer, which leaves
/// the control connection unusable: the error is one that retires it (`map_err`).
async fn listing_lines(
    ftp: &mut Ftp,
    cmd: String,
    encoding: &'static encoding_rs::Encoding,
) -> Result<Vec<String>, FtpError> {
    use tokio::io::AsyncBufReadExt;
    let too_large =
        || FtpError::ConnectionError(io::Error::other("the remote listing is too large"));
    let (_, stream) = ftp
        .custom_data_command(cmd, &[Status::AboutToSend, Status::AlreadyOpen])
        .await?;
    let mut reader = tokio::io::BufReader::new(stream.take(MAX_LISTING_BYTES + 1));
    let (mut lines, mut read, mut buf) = (Vec::new(), 0u64, Vec::new());
    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .await
            .map_err(FtpError::ConnectionError)?;
        if n == 0 {
            break;
        }
        read += n as u64;
        if read > MAX_LISTING_BYTES || lines.len() >= MAX_LISTING_LINES {
            return Err(too_large());
        }
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.is_empty() {
            lines.push(encoding.decode_without_bom_handling(line).0.into_owned());
        }
    }
    reader.into_inner().into_inner().finish().await?;
    Ok(lines)
}

/// Whether a refused listing of a folder that exists says that nothing is in it, rather than
/// that it could not be read.
fn says_nothing_there(reply: &str) -> bool {
    let reply = reply.to_lowercase();
    [
        "no such file",
        "no file",
        "not found",
        "cannot find",
        "empty",
    ]
    .iter()
    .any(|s| reply.contains(s))
}

fn status_code(e: &FtpError) -> Option<u32> {
    match e {
        FtpError::UnexpectedResponse(r) => Some(r.status.code()),
        _ => None,
    }
}

/// Every 2xx and 3xx reply, for commands whose exact success code varies by server.
fn positive() -> Vec<Status> {
    (200..400)
        .map(Status::from)
        .filter(|s| *s != Status::Unknown)
        .collect()
}

fn unix(t: SystemTime) -> Option<u32> {
    t.duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as u32)
}

/// A folder listing and when it was read.
type CachedListing = (Instant, Arc<Vec<RemoteEntry>>);

struct Conn {
    ftp: Ftp,
    feats: Arc<Features>,
    last_used: Instant,
}

pub struct Pool {
    cfg: FtpShare,
    tls: Option<Arc<ClientConfig>>,
    refused: super::tls::Refused,
    encoding: &'static encoding_rs::Encoding,
    permits: Arc<Semaphore>,
    idle: Mutex<Vec<Conn>>,
    /// Cleared once the server refuses `EPSV`, so later connections go straight to `PASV`.
    epsv: AtomicBool,
    listings: Mutex<HashMap<String, CachedListing>>,
    health: Arc<super::health::Health>,
    /// Stats and log tails waiting for a connection, shared by identical requests.
    stats: Batches<String, FileAttributes>,
    tails: Batches<(String, u64), Arc<Vec<u8>>>,
}

/// A read this close to the end of a file is fetched whole and shared with readers
/// asking for the same place at the same time (accounts following one log).
const TAIL_SHARE: u64 = 256 * 1024;
/// A shared tail stops here even if the file grew this much since its size was read.
const TAIL_MAX: usize = 4 * 1024 * 1024;

/// A borrowed connection, returned to the pool when dropped unless it broke.
pub struct Lease {
    conn: Option<Conn>,
    pool: Arc<Pool>,
    broken: bool,
    _permit: OwnedSemaphorePermit,
}

impl Lease {
    fn ftp(&mut self) -> &mut Ftp {
        &mut self.conn.as_mut().expect("lease holds a connection").ftp
    }

    fn feats(&self) -> &Features {
        &self.conn.as_ref().expect("lease holds a connection").feats
    }

    fn has(&self, feat: &str) -> bool {
        self.feats().contains_key(feat)
    }

    /// The outcome of a timed command; a timeout or a lost connection breaks the lease.
    fn settle<T>(
        &mut self,
        r: Result<Result<T, FtpError>, tokio::time::error::Elapsed>,
        timeout: &str,
    ) -> FsResult<T> {
        match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(map_err(e, &mut self.broken)),
            Err(_) => {
                self.broken = true;
                Err(FsError::Failure(timeout.into()))
            }
        }
    }
}

/// Runs one command on a lease with the command timeout.
macro_rules! run {
    ($lease:expr, |$f:ident| $call:expr) => {{
        let lease: &mut Lease = $lease;
        let limit: Duration = lease.pool.cfg.command_timeout.into();
        let r = {
            let $f = lease.ftp();
            tokio::time::timeout(limit, $call).await
        };
        lease.settle(r, "the remote server did not answer in time")
    }};
}

/// Runs a data command, falling back from `EPSV` to `PASV` the first time the server
/// refuses it (when `passive_cmd = auto`).
macro_rules! data {
    ($pool:expr, $lease:expr, |$f:ident| $call:expr) => {{
        let pool: &Pool = $pool;
        let lease: &mut Lease = $lease;
        let limit: Duration = pool.cfg.data_timeout.into();
        let first = {
            let $f = lease.ftp();
            tokio::time::timeout(limit, $call).await
        };
        match first {
            Ok(Err(e)) if pool.epsv_refused(&e) => {
                lease.ftp().set_mode(Mode::Passive);
                let again = {
                    let $f = lease.ftp();
                    tokio::time::timeout(limit, $call).await
                };
                lease.settle(again, "the remote data connection timed out")
            }
            r => lease.settle(r, "the remote data connection timed out"),
        }
    }};
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(mut conn) = self.conn.take()
            && !self.broken
        {
            conn.last_used = Instant::now();
            self.pool.idle.lock().expect("idle lock").push(conn);
        }
    }
}

impl Pool {
    pub fn new(cfg: FtpShare, health: Arc<super::health::Health>) -> FsResult<Self> {
        let (tls, refused) = match cfg.tls {
            FtpTls::None => (None, super::tls::Refused::default()),
            _ => {
                let pin = cfg
                    .pin_sha256
                    .as_deref()
                    .map(daemun_core::remote::parse_pin)
                    .transpose()
                    .map_err(FsError::Failure)?;
                let (tls, refused) = super::tls::client_config(cfg.tls_min, cfg.ca.as_deref(), pin)
                    .map_err(|e| FsError::Failure(e.to_string()))?;
                (Some(tls), refused)
            }
        };
        let encoding = encoding_for(&cfg.encoding)?;
        Ok(Self {
            permits: Arc::new(Semaphore::new(cfg.max_connections.max(1) as usize)),
            epsv: AtomicBool::new(cfg.passive_cmd != PassiveCmd::Pasv),
            tls,
            refused,
            encoding,
            idle: Mutex::new(Vec::new()),
            listings: Mutex::new(HashMap::new()),
            stats: Batches::new(),
            tails: Batches::new(),
            health,
            cfg,
        })
    }

    /// SHA-256 of the certificate this pool last refused.
    pub fn refused_certificate(&self) -> Option<String> {
        self.refused.fingerprint()
    }

    /// The same, once for each refusal.
    pub fn take_refused(&self) -> Option<String> {
        self.refused.take()
    }

    pub fn health(&self) -> &Arc<super::health::Health> {
        &self.health
    }

    /// Background check (§20.2): reconnects a failed share when its wait is over, and
    /// sends `NOOP` on an open, unused connection. Never opens a connection just to check.
    pub async fn check(self: &Arc<Self>) {
        if self.health.retry_due() {
            let _ = self.lease().await; // dropped: the new connection waits in the pool
            return;
        }
        if !self.health.take_probe() {
            return;
        }
        let Ok(permit) = self.permits.clone().try_acquire_owned() else {
            return; // in use, so it answered recently enough
        };
        let conn = self.idle.lock().expect("idle lock").pop();
        let Some(mut conn) = conn else { return };
        if conn.last_used.elapsed() > self.cfg.idle_timeout.into() {
            return;
        }
        let wait: Duration = self.cfg.command_timeout.into();
        if matches!(
            tokio::time::timeout(wait, conn.ftp.noop()).await,
            Ok(Ok(()))
        ) {
            self.health.probed();
            self.idle.lock().expect("idle lock").push(conn);
            return;
        }
        drop((conn, permit));
        tracing::debug!(share = %self.health.share(), "idle connection did not answer NOOP; reconnecting");
        let _ = self.lease().await;
    }

    /// "Reconnect now": closes every idle connection and tries at once.
    pub async fn reconnect(self: &Arc<Self>) -> FsResult<()> {
        self.idle.lock().expect("idle lock").clear();
        self.health.reset();
        self.lease().await.map(drop)
    }

    /// Borrows a connection: an idle one that still answers, or a new one.
    pub async fn lease(self: &Arc<Self>) -> FsResult<Lease> {
        // Before waiting for a free connection: a share that is down fails at once.
        let ticket = self.health.enter()?;
        let wait: Duration = self.cfg.command_timeout.into();
        let permit = tokio::time::timeout(wait, self.permits.clone().acquire_owned())
            .await
            .map_err(|_| FsError::Failure("all connections to the remote server are busy".into()))?
            .map_err(|_| FsError::Failure("pool closed".into()))?;
        loop {
            let conn = self.idle.lock().expect("idle lock").pop();
            let Some(mut conn) = conn else { break };
            let age = conn.last_used.elapsed();
            if age > self.cfg.idle_timeout.into() {
                continue; // dropped: closes the socket
            }
            if age > self.cfg.keepalive.into()
                && tokio::time::timeout(wait, conn.ftp.noop())
                    .await
                    .map_or(true, |r| r.is_err())
            {
                continue;
            }
            ticket.ok();
            return Ok(Lease {
                conn: Some(conn),
                pool: self.clone(),
                broken: false,
                _permit: permit,
            });
        }
        // Queued behind an operation that found the server down: fail now, not after retries.
        let ticket = ticket.recheck()?;
        // After a failure, one attempt: the wait between tries is the health's.
        let tried = if ticket.single() {
            self.connect().await
        } else {
            self.connect_with_retries().await
        };
        let conn = match tried {
            Ok(c) => {
                ticket.ok();
                c
            }
            Err(e) => {
                ticket.fail(&e);
                return Err(e);
            }
        };
        Ok(Lease {
            conn: Some(conn),
            pool: self.clone(),
            broken: false,
            _permit: permit,
        })
    }

    async fn connect_with_retries(&self) -> FsResult<Conn> {
        let mut delay: Duration = self.cfg.retry_delay.into();
        let mut tries = 0;
        let refused = self.refused.count();
        loop {
            match self.connect().await {
                Ok(c) => return Ok(c),
                // A refused login or certificate will not get better by trying again.
                Err(e @ FsError::Denied(_)) => return Err(e),
                Err(e) if self.refused.count() != refused => return Err(e),
                Err(e) if tries >= self.cfg.retries => return Err(e),
                Err(e) => {
                    tracing::debug!(error = %e, host = %self.cfg.host, "ftp connect failed; retrying");
                    tries += 1;
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
            }
        }
    }

    fn domain(&self) -> &str {
        self.cfg.server_name.as_deref().unwrap_or(&self.cfg.host)
    }

    async fn resolve(&self) -> FsResult<SocketAddr> {
        tokio::net::lookup_host((self.cfg.host.as_str(), self.cfg.port()))
            .await
            .map_err(|e| FsError::Failure(format!("cannot resolve {}: {e}", self.cfg.host)))?
            .next()
            .ok_or_else(|| FsError::Failure(format!("cannot resolve {}", self.cfg.host)))
    }

    /// Connects, secures and logs in, within one deadline: a server that accepts the
    /// connection and then says nothing (the welcome line, `FEAT`, `TYPE` have no timeout
    /// of their own) must not hold up a reconnect for ever.
    async fn connect(&self) -> FsResult<Conn> {
        let c = &self.cfg;
        let connect: Duration = c.connect_timeout.into();
        let cmd: Duration = c.command_timeout.into();
        tokio::time::timeout(connect * 2 + cmd * 2, self.connect_steps())
            .await
            .map_err(|_| FsError::Failure(format!("connection to {}: no answer in time", c.host)))?
    }

    /// The steps `share test` reports one by one.
    async fn connect_steps(&self) -> FsResult<Conn> {
        let c = &self.cfg;
        let addr = self.resolve().await?;
        let limit: Duration = c.connect_timeout.into();
        let fail = |what: &str, e: FtpError| FsError::Failure(format!("{what}: {e}"));
        let timed_out = |what: &str| FsError::Failure(format!("{what}: timed out"));
        // Each connection keeps its own TLS sessions: a data connection must resume the
        // session of its own control connection, which servers such as vsftpd
        // (`require_ssl_reuse`) check; a shared cache hands out whichever came last.
        let tls = self.tls.as_ref().map(|cfg| {
            let mut own = (**cfg).clone();
            own.resumption = Resumption::in_memory_sessions(8);
            Arc::new(own)
        });
        let mut ftp = match (c.tls, &tls) {
            (FtpTls::Implicit, Some(cfg)) => tokio::time::timeout(
                limit,
                Ftp::connect_secure_implicit(addr, connector(cfg), self.domain()),
            )
            .await
            .map_err(|_| timed_out("TLS connection"))?
            .map_err(|e| fail("TLS connection", e))?,
            _ => Ftp::connect_timeout(addr, limit)
                .await
                .map_err(|e| fail("connection", e))?,
        };
        if let (FtpTls::Explicit | FtpTls::ExplicitIfAvailable, Some(cfg)) = (c.tls, &tls) {
            let secured =
                tokio::time::timeout(limit, ftp.into_secure(connector(cfg), self.domain()))
                    .await
                    .map_err(|_| timed_out("TLS"))?;
            ftp = match secured {
                Ok(f) => f,
                Err(e @ FtpError::UnexpectedResponse(_))
                    if c.tls == FtpTls::ExplicitIfAvailable =>
                {
                    self.without_tls(addr, limit)
                        .await?
                        .ok_or_else(|| fail("TLS", e))?
                }
                Err(e) => return Err(fail("TLS", e)),
            };
        }
        ftp.set_passive_nat_workaround(c.passive_host == PassiveHost::Control);
        ftp.set_mode(if self.epsv.load(Ordering::Relaxed) {
            Mode::ExtendedPassive
        } else {
            Mode::Passive
        });
        ftp.set_encoding(NameEncoding(self.encoding)).await;
        let password = match &c.password {
            Some(p) => p.reveal().map_err(|e| FsError::Failure(e.to_string()))?,
            None if c.user == "anonymous" => "daemun@".into(),
            None => String::new(),
        };
        let cmd: Duration = c.command_timeout.into();
        match tokio::time::timeout(cmd, ftp.login(c.user.as_str(), password.as_str())).await {
            Err(_) => return Err(timed_out("login")),
            Ok(Err(FtpError::UnexpectedResponse(r))) if matches!(r.status.code(), 530 | 430) => {
                return Err(FsError::Denied(format!(
                    "login: {}",
                    String::from_utf8_lossy(&r.body).trim()
                )));
            }
            Ok(Err(FtpError::UnexpectedResponse(r))) if r.status.code() == 332 => {
                let Some(acct) = &c.account else {
                    return Err(FsError::Denied(
                        "login: the server asks for an account (set account)".into(),
                    ));
                };
                ftp.custom_command(format!("ACCT {acct}"), &positive())
                    .await
                    .map_err(|e| fail("ACCT", e))?;
            }
            Ok(Err(e)) => return Err(fail("login", e)),
            Ok(Ok(())) => {}
        }
        if c.tls == FtpTls::Implicit {
            // Explicit TLS asked for this on the way in. Without it many servers keep data
            // connections in the clear or refuse them. One that knows neither command protects
            // them anyway; either way this end only ever speaks TLS on them.
            for line in ["PBSZ 0", "PROT P"] {
                match tokio::time::timeout(cmd, ftp.custom_command(line, &positive())).await {
                    Err(_) => return Err(timed_out(line)),
                    Ok(Err(FtpError::UnexpectedResponse(r))) => {
                        tracing::debug!(host = %c.host, "{line} refused: {}", r.status.code());
                    }
                    Ok(Err(e)) => return Err(fail(line, e)),
                    Ok(Ok(_)) => {}
                }
            }
        }
        let feats = Arc::new(ftp.feat().await.unwrap_or_default());
        let utf8 = self.encoding == encoding_rs::UTF_8;
        let send_utf8 = match c.utf8_opts {
            AutoOnOff::On => true,
            AutoOnOff::Off => false,
            AutoOnOff::Auto => utf8 && feats.contains_key("UTF8"),
        };
        if send_utf8 {
            let res = ftp.custom_command("OPTS UTF8 ON", &positive()).await;
            if c.utf8_opts == AutoOnOff::On {
                res.map_err(|e| fail("OPTS UTF8 ON", e))?;
            }
        }
        ftp.transfer_type(match c.transfer_type {
            TransferType::Binary => FileType::Binary,
            TransferType::Ascii => FileType::Ascii(suppaftp::types::FormatControl::Default),
        })
        .await
        .map_err(|e| fail("TYPE", e))?;
        for line in &c.init_commands {
            tokio::time::timeout(cmd, ftp.custom_command(line, &positive()))
                .await
                .map_err(|_| timed_out(line))?
                .map_err(|e| fail(line, e))?;
        }
        Ok(Conn {
            ftp,
            feats,
            last_used: Instant::now(),
        })
    }

    /// A plain connection for `tls = explicit_if_available`, but only to a server that turns
    /// `AUTH TLS` down: None when it takes it, so that what went wrong after that (a
    /// certificate, `PROT P`) never ends in a password sent in the clear.
    async fn without_tls(&self, addr: SocketAddr, limit: Duration) -> FsResult<Option<Ftp>> {
        let c = &self.cfg;
        let fail = |e: FtpError| FsError::Failure(format!("connection: {e}"));
        let mut ftp = Ftp::connect_timeout(addr, limit).await.map_err(fail)?;
        let answer = tokio::time::timeout(limit, ftp.custom_command("AUTH TLS", &positive()))
            .await
            .map_err(|_| FsError::Failure("AUTH TLS: timed out".into()))?;
        match answer {
            Ok(_) => Ok(None),
            Err(e) if matches!(status_code(&e), Some(500..=599)) => {
                if c.pin_sha256.is_some() || c.ca.is_some() {
                    return Err(FsError::Failure(
                        "TLS: the server no longer offers it, although this share trusts its \
                         certificate; not sending the password unprotected"
                            .into(),
                    ));
                }
                tracing::warn!(host = %c.host, "the server offers no TLS; the password and files travel unprotected");
                Ok(Some(ftp))
            }
            Err(e) => Err(fail(e)),
        }
    }

    /// Whether `e` is the server refusing `EPSV`; from then on this pool uses `PASV`. Some
    /// answer `EPSV` as if they took it and then say 425, "use PORT, PASV or EPSV first".
    fn epsv_refused(&self, e: &FtpError) -> bool {
        let refused = self.cfg.passive_cmd == PassiveCmd::Auto
            && matches!(status_code(e), Some(425 | 500..=504))
            && self.epsv.swap(false, Ordering::Relaxed);
        if refused {
            tracing::info!(host = %self.cfg.host, "remote server refuses EPSV; using PASV");
        }
        refused
    }

    fn forget_listing(&self, dir: &str) {
        self.listings.lock().expect("listing lock").remove(dir);
    }

    pub async fn list(self: &Arc<Self>, path: &str) -> FsResult<Vec<RemoteEntry>> {
        Ok(self
            .listing(path)
            .await?
            .iter()
            .map(|e| RemoteEntry {
                name: e.name.clone(),
                attrs: e.attrs.clone(),
            })
            .collect())
    }

    async fn listing(self: &Arc<Self>, path: &str) -> FsResult<Arc<Vec<RemoteEntry>>> {
        let ttl: Duration = self.cfg.list_cache.into();
        if !ttl.is_zero()
            && let Some((at, entries)) = self.listings.lock().expect("listing lock").get(path)
            && at.elapsed() < ttl
        {
            return Ok(entries.clone());
        }
        let mut lease = self.lease().await?;
        let use_mlsd = match self.cfg.list_cmd {
            ListCmd::Mlsd => true,
            ListCmd::Auto => lease.has("MLST") || lease.has("MLSD"),
            ListCmd::List | ListCmd::ListAll => false,
        };
        let hidden = self.cfg.show_hidden || self.cfg.list_cmd == ListCmd::ListAll;
        let cmd = if use_mlsd {
            format!("MLSD {path}")
        } else if hidden {
            format!("LIST -a {path}")
        } else {
            format!("LIST {path}")
        };
        let enc = self.encoding;
        let listed = data!(self, &mut lease, |f| async {
            match listing_lines(f, cmd.clone(), enc).await {
                Err(FtpError::UnexpectedResponse(r)) if matches!(r.status.code(), 450 | 550) => {
                    Ok(Err(r))
                }
                r => r.map(Ok),
            }
        })?;
        let lines = match listed {
            Ok(lines) => lines,
            Err(r) => {
                let text = enc
                    .decode_without_bom_handling(&r.body)
                    .0
                    .trim()
                    .to_string();
                tracing::info!(host = %self.cfg.host, path = %path, reply = %text, "the remote server refused a listing");
                let refused = map_err(FtpError::UnexpectedResponse(r), &mut lease.broken);
                if !matches!(refused, FsError::NotFound) {
                    return Err(refused);
                }
                // Some servers answer this for an empty folder too. Every path sent is
                // absolute, so the connection may stay in the folder.
                let cwd = format!("CWD {path}");
                run!(&mut lease, |f| f.custom_command(cwd.as_str(), &positive()))?;
                if !says_nothing_there(&text) {
                    return Err(FsError::Failure(format!("remote server: {text}")));
                }
                Vec::new()
            }
        };
        drop(lease);
        let offset = self.cfg.tz_offset_minutes().unwrap_or(0);
        let mut entries = Vec::new();
        for line in &lines {
            let parsed = if use_mlsd {
                ListParser::parse_mlsd(line).ok()
            } else {
                parse_list_line(line, self.cfg.list_format)
            };
            let Some(f) = parsed else {
                if !line.trim().is_empty() && !line.starts_with("total ") {
                    tracing::warn!(host = %self.cfg.host, line = %line, "skipped a listing line that could not be read");
                }
                continue;
            };
            let name = f.name();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                continue;
            }
            if name.contains('\u{FFFD}') {
                tracing::warn!(host = %self.cfg.host, name = %name, encoding = %self.encoding.name(), "hid a name the share's encoding cannot read");
                continue;
            }
            let mut mtime = unix(f.modified());
            if !use_mlsd && let Some(t) = mtime {
                mtime = Some((i64::from(t) - i64::from(offset) * 60).max(0) as u32);
            }
            let attrs = if f.is_directory() {
                dir_attrs(mtime)
            } else {
                file_attrs(f.size() as u64, mtime)
            };
            entries.push(RemoteEntry {
                name: name.to_string(),
                attrs,
            });
        }
        let entries = Arc::new(entries);
        if !ttl.is_zero() {
            self.listings
                .lock()
                .expect("listing lock")
                .insert(path.to_string(), (Instant::now(), entries.clone()));
        }
        Ok(entries)
    }

    pub async fn stat(self: &Arc<Self>, path: &str) -> FsResult<FileAttributes> {
        if path == "/" || path == self.cfg.root.trim_end_matches('/') || path.is_empty() {
            return Ok(dir_attrs(None));
        }
        self.stats
            .run(path.to_string(), |batch| self.stat_now(path, batch))
            .await
    }

    async fn stat_now(
        self: &Arc<Self>,
        path: &str,
        batch: Arc<Batch<FileAttributes>>,
    ) -> FsResult<FileAttributes> {
        let mut lease = self.lease().await?;
        batch.send();
        if lease.has("MLST") {
            let p = path.to_string();
            let fact = run!(&mut lease, |f| f.mlst(Some(&p)));
            match fact {
                Ok(line) => {
                    if let Ok(f) = ListParser::parse_mlst(&line) {
                        let mtime = unix(f.modified());
                        return Ok(if f.is_directory() {
                            dir_attrs(mtime)
                        } else {
                            file_attrs(f.size() as u64, mtime)
                        });
                    }
                }
                Err(FsError::NotFound) => return Err(FsError::NotFound),
                Err(_) if lease.broken => return Err(FsError::Failure("remote server".into())),
                Err(_) => {}
            }
        }
        // No MLST: SIZE answers for a file as it is now, where the folder listing may be
        // `list_cache` old, which would hold back a growing log (docs/DESIGN.md §16.6).
        // In ASCII mode SIZE may count converted bytes, so only in binary.
        if lease.has("SIZE") && self.cfg.transfer_type == TransferType::Binary {
            let p = path.to_string();
            match run!(&mut lease, |f| f.size(&p)) {
                Ok(size) => {
                    let mtime = if lease.has("MDTM") {
                        let cmd = format!("MDTM {path}");
                        run!(&mut lease, |f| f.custom_command(cmd.as_str(), &positive()))
                            .ok()
                            .and_then(|r| parse_mdtm(&String::from_utf8_lossy(&r.body)))
                    } else {
                        None
                    };
                    drop(lease);
                    let mtime = match mtime {
                        Some(t) => Some(t),
                        None => self.listed(path).await.and_then(|a| a.mtime),
                    };
                    return Ok(file_attrs(size as u64, mtime));
                }
                Err(_) if lease.broken => return Err(FsError::Failure("remote server".into())),
                // A folder or a missing file: the listing tells which.
                Err(_) => {}
            }
        }
        drop(lease);
        self.listed(path).await.ok_or(FsError::NotFound)
    }

    /// The entry for `path` in its folder's listing (cached for the next stat).
    async fn listed(self: &Arc<Self>, path: &str) -> Option<FileAttributes> {
        let name = super::file_name(path);
        self.listing(&parent(path))
            .await
            .ok()?
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.attrs.clone())
    }

    /// The file from `offset` to its end, read once for everyone asking for the same
    /// place while it waits for a connection.
    async fn tail(self: &Arc<Self>, path: &str, offset: u64) -> FsResult<Arc<Vec<u8>>> {
        self.tails
            .run((path.to_string(), offset), |batch| async move {
                let mut lease = self.lease().await?;
                batch.send();
                // Without REST the server sends from the start: skip to `offset`.
                let mut skip = 0;
                if offset > 0 && run!(&mut lease, |f| f.resume_transfer(offset as usize)).is_err() {
                    if lease.broken {
                        return Err(FsError::Failure("remote server".into()));
                    }
                    skip = offset;
                }
                let p = path.to_string();
                let mut stream = data!(self, &mut lease, |f| f.retr_as_stream(p.as_str()))?;
                let limit: Duration = self.cfg.data_timeout.into();
                let mut data = Vec::new();
                let mut chunk = vec![0u8; 64 * 1024];
                loop {
                    let n = match tokio::time::timeout(limit, stream.read(&mut chunk)).await {
                        Ok(Ok(n)) => n,
                        Ok(Err(e)) => {
                            lease.broken = true;
                            return Err(FsError::Failure(format!("remote download: {e}")));
                        }
                        Err(_) => {
                            lease.broken = true;
                            return Err(FsError::Failure("the remote download timed out".into()));
                        }
                    };
                    if n == 0 {
                        if let Err(e) = stream.finish().await {
                            return Err(map_err(e, &mut lease.broken));
                        }
                        break;
                    }
                    let drop_n = (skip.min(n as u64)) as usize;
                    skip -= drop_n as u64;
                    data.extend_from_slice(&chunk[drop_n..n]);
                    if data.len() >= TAIL_MAX {
                        data.truncate(TAIL_MAX);
                        let limit: Duration = self.cfg.command_timeout.into();
                        let ok = tokio::time::timeout(limit, lease.ftp().abort(stream))
                            .await
                            .is_ok_and(|r| r.is_ok());
                        lease.broken |= !ok;
                        break;
                    }
                }
                Ok(Arc::new(data))
            })
            .await
    }

    pub async fn mkdir(self: &Arc<Self>, path: &str) -> FsResult<()> {
        let mut lease = self.lease().await?;
        let p = path.to_string();
        run!(&mut lease, |f| f.mkdir(&p))?;
        self.forget_listing(&parent(path));
        Ok(())
    }

    pub async fn remove(self: &Arc<Self>, path: &str, dir: bool) -> FsResult<()> {
        let mut lease = self.lease().await?;
        let p = path.to_string();
        if dir {
            run!(&mut lease, |f| f.rmdir(&p))?;
        } else {
            run!(&mut lease, |f| f.rm(&p))?;
        }
        self.forget_listing(&parent(path));
        self.forget_listing(path);
        Ok(())
    }

    pub async fn rename(self: &Arc<Self>, from: &str, to: &str) -> FsResult<()> {
        let mut lease = self.lease().await?;
        let (a, b) = (from.to_string(), to.to_string());
        run!(&mut lease, |f| f.rename(&a, &b))?;
        self.forget_listing(&parent(from));
        self.forget_listing(&parent(to));
        Ok(())
    }

    pub async fn set_attrs(self: &Arc<Self>, path: &str, a: &FileAttributes) -> FsResult<()> {
        if a.size.is_some() {
            return Err(FsError::Failure(
                "a remote FTP file cannot be resized".into(),
            ));
        }
        if let Some(mtime) = a.mtime
            && self.cfg.preserve_mtime
        {
            let mut lease = self.lease().await?;
            if lease.has("MFMT") {
                let stamp = mfmt_stamp(mtime);
                let cmd = format!("MFMT {stamp} {path}");
                // Times are best effort: WinSCP warns on every failure, so stay quiet.
                let _ = run!(&mut lease, |f| f.custom_command(cmd.as_str(), &positive()));
                self.forget_listing(&parent(path));
            }
        }
        Ok(())
    }

    pub async fn open(self: &Arc<Self>, path: &str, how: WriteOpen) -> FsResult<FtpFile> {
        if how.read && how.write {
            return Err(FsError::Failure(
                "a remote FTP file can be opened to read or to write, not both".into(),
            ));
        }
        if !how.write {
            let attrs = self.stat(path).await?;
            if attrs.permissions.is_some_and(|p| p & 0o170000 == 0o040000) {
                return Err(FsError::Failure("not a file".into()));
            }
            return Ok(FtpFile::Read(Reader {
                pool: self.clone(),
                path: path.to_string(),
                lease: None,
                stream: None,
                pos: 0,
                size: attrs.size,
                eof: false,
                tail: None,
            }));
        }
        let existing = match self.stat(path).await {
            Ok(a) => Some(a),
            Err(FsError::NotFound) => None,
            Err(e) => return Err(e),
        };
        if existing.is_some() && how.create && how.exclusive {
            return Err(FsError::Exists);
        }
        if existing.is_none() && !how.create {
            return Err(FsError::NotFound);
        }
        let size = existing.as_ref().and_then(|a| a.size).unwrap_or(0);
        let fresh = existing.is_none();
        Ok(FtpFile::Write(Writer {
            pool: self.clone(),
            path: path.to_string(),
            lease: None,
            stream: None,
            pos: 0,
            existing_size: existing.map(|_| size),
            truncate: how.truncate || fresh,
            append: how.append,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            failed: false,
            mtime: None,
        }))
    }
}

fn connector(cfg: &Arc<ClientConfig>) -> AsyncRustlsConnector {
    AsyncRustlsConnector::from(TlsConnector::from(cfg.clone()))
}

/// An `MDTM` reply, `213 YYYYMMDDHHMMSS[.sss]` in UTC (RFC 3659 §3), as Unix seconds.
fn parse_mdtm(reply: &str) -> Option<u32> {
    let reply = reply.trim();
    let stamp = reply.strip_prefix("213").unwrap_or(reply).trim();
    let digits = stamp.get(..14)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| digits[r].parse::<u32>().ok();
    let (y, mo, d) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let (h, mi, sec) = (n(8..10)?, n(10..12)?, n(12..14)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let days = crate::audit::days_from_civil(i64::from(y), mo, d);
    let secs = days * 86_400 + i64::from(h * 3600 + mi * 60 + sec);
    u32::try_from(secs).ok()
}

fn mfmt_stamp(mtime: u32) -> String {
    let secs = i64::from(mtime);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn parse_list_line(line: &str, format: ListFormat) -> Option<ListFile> {
    match format {
        ListFormat::Unix => ListParser::parse_posix(line).ok(),
        ListFormat::Dos => ListParser::parse_dos(line).ok(),
        ListFormat::Auto => ListParser::parse_posix(line)
            .or_else(|_| ListParser::parse_dos(line))
            .ok(),
    }
}

pub enum FtpFile {
    Read(Reader),
    Write(Writer),
}

impl FtpFile {
    pub async fn read(&mut self, offset: u64, len: u32) -> FsResult<Vec<u8>> {
        match self {
            FtpFile::Read(r) => r.read(offset, len).await,
            FtpFile::Write(_) => Err(FsError::Failure("opened for writing".into())),
        }
    }

    pub async fn write(&mut self, offset: u64, data: Vec<u8>) -> FsResult<()> {
        match self {
            FtpFile::Write(w) => w.write(offset, data).await,
            FtpFile::Read(_) => Err(FsError::Failure("opened for reading".into())),
        }
    }

    pub async fn fstat(&mut self) -> FsResult<FileAttributes> {
        Ok(match self {
            FtpFile::Read(r) => file_attrs(r.size.unwrap_or(0), None),
            FtpFile::Write(w) => file_attrs(w.pos.max(w.existing_size.unwrap_or(0)), None),
        })
    }

    /// Times wait for the upload to finish; a size other than where the upload stands
    /// cannot be done.
    pub async fn set_attrs(&mut self, a: &FileAttributes) -> FsResult<()> {
        match self {
            FtpFile::Write(w) => {
                if let Some(size) = a.size
                    && size != w.pos
                {
                    return Err(FsError::Failure(
                        "a remote FTP file cannot be resized".into(),
                    ));
                }
                if a.mtime.is_some() {
                    w.mtime = a.mtime;
                }
                Ok(())
            }
            FtpFile::Read(_) => Ok(()),
        }
    }

    pub async fn close(self) -> FsResult<()> {
        match self {
            FtpFile::Read(r) => {
                r.close().await;
                Ok(())
            }
            FtpFile::Write(w) => w.close().await,
        }
    }
}

pub struct Reader {
    pool: Arc<Pool>,
    path: String,
    lease: Option<Lease>,
    stream: Option<Transfer>,
    pos: u64,
    size: Option<u64>,
    eof: bool,
    /// The end of the file from `tail` on, fetched in one go and maybe shared.
    tail: Option<(u64, Arc<Vec<u8>>)>,
}

impl Reader {
    async fn read(&mut self, offset: u64, len: u32) -> FsResult<Vec<u8>> {
        if let Some((at, data)) = &self.tail
            && offset >= *at
            && offset < at + data.len() as u64
        {
            let from = (offset - at) as usize;
            let to = (from + len as usize).min(data.len());
            return Ok(data[from..to].to_vec());
        }
        if self.stream.is_some() && offset != self.pos {
            self.stop().await;
        }
        if self.stream.is_none() {
            let at_end = (self.eof && offset >= self.pos) || self.size.is_some_and(|s| offset >= s);
            // Nothing is streaming: give the connection back before asking for another.
            self.lease = None;
            if at_end {
                // A log keeps growing under a handle held open (`tail -f`): look again
                // rather than answer end-of-file for good.
                self.size = self.pool.stat(&self.path).await?.size;
                if self.size.is_none_or(|s| offset >= s) {
                    return Ok(Vec::new());
                }
            }
            if let Some(size) = self.size
                && size - offset <= TAIL_SHARE
                && self.pool.cfg.resume
                && offset > 0
            {
                let data = self.pool.tail(&self.path, offset).await?;
                let n = data.len().min(len as usize);
                let out = data[..n].to_vec();
                self.pos = offset + data.len() as u64;
                self.eof = true;
                self.size = Some(self.size.unwrap_or(0).max(self.pos));
                self.tail = Some((offset, data));
                return Ok(out);
            }
            self.start(offset).await?;
        }
        let limit: Duration = self.pool.cfg.data_timeout.into();
        let mut buf = vec![0u8; len as usize];
        let mut got = 0;
        let stream = self.stream.as_mut().expect("started above");
        while got < buf.len() {
            let n = match tokio::time::timeout(limit, stream.read(&mut buf[got..])).await {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => {
                    self.fail();
                    return Err(FsError::Failure(format!("remote download: {e}")));
                }
                Err(_) => {
                    self.fail();
                    return Err(FsError::Failure("the remote download timed out".into()));
                }
            };
            if n == 0 {
                let stream = self.stream.take().expect("reading it");
                if let Err(e) = stream.finish().await {
                    let lease = self.lease.as_mut().expect("lease while streaming");
                    return Err(map_err(e, &mut lease.broken));
                }
                self.eof = true;
                // Back to the pool: a handle held open at the end (`tail -f`) must not
                // keep a connection, and looking again needs one.
                self.lease = None;
                break;
            }
            got += n;
        }
        self.pos += got as u64;
        buf.truncate(got);
        Ok(buf)
    }

    /// Opens `RETR` at `offset`: with `REST` when allowed, else from the start, skipping.
    async fn start(&mut self, offset: u64) -> FsResult<()> {
        if self.lease.is_none() {
            self.lease = Some(self.pool.lease().await?);
        }
        let pool = self.pool.clone();
        let lease = self.lease.as_mut().expect("leased above");
        let mut skip = 0;
        if offset > 0 {
            let rest =
                pool.cfg.resume && run!(lease, |f| f.resume_transfer(offset as usize)).is_ok();
            if !rest {
                if lease.broken {
                    return Err(FsError::Failure("remote server".into()));
                }
                skip = offset;
            }
        }
        let path = self.path.clone();
        let stream = data!(&pool, lease, |f| f.retr_as_stream(path.as_str()))?;
        self.stream = Some(stream);
        self.pos = offset;
        self.eof = false;
        if skip > 0 {
            let mut left = skip;
            let mut sink = vec![0u8; 64 * 1024];
            let stream = self.stream.as_mut().expect("just set");
            while left > 0 {
                let want = left.min(sink.len() as u64) as usize;
                let n = stream
                    .read(&mut sink[..want])
                    .await
                    .map_err(|e| FsError::Failure(format!("remote download: {e}")))?;
                if n == 0 {
                    break;
                }
                left -= n as u64;
            }
        }
        Ok(())
    }

    /// Aborts a running download so the connection can be used again.
    async fn stop(&mut self) {
        if let (Some(stream), Some(lease)) = (self.stream.take(), self.lease.as_mut()) {
            let limit: Duration = self.pool.cfg.command_timeout.into();
            let ok = tokio::time::timeout(limit, lease.ftp().abort(stream))
                .await
                .is_ok_and(|r| r.is_ok());
            if !ok {
                lease.broken = true;
                self.lease = None;
            }
        }
    }

    fn fail(&mut self) {
        self.stream = None;
        if let Some(l) = self.lease.as_mut() {
            l.broken = true;
        }
        self.lease = None;
    }

    async fn close(mut self) {
        self.stop().await;
    }
}

pub struct Writer {
    pool: Arc<Pool>,
    path: String,
    lease: Option<Lease>,
    stream: Option<Transfer>,
    /// Where the next byte goes in the remote file.
    pos: u64,
    existing_size: Option<u64>,
    truncate: bool,
    append: bool,
    pending: BTreeMap<u64, Vec<u8>>,
    pending_bytes: usize,
    failed: bool,
    mtime: Option<u32>,
}

/// An upload dropped without `close` (the client went away, or the mount changed under it)
/// is aborted, so a plain FTP server does not take the end of the data as a complete file.
impl Drop for Writer {
    fn drop(&mut self) {
        let (Some(stream), Some(mut lease)) = (self.stream.take(), self.lease.take()) else {
            return;
        };
        tracing::warn!(host = %self.pool.cfg.host, path = %self.path, "remote upload abandoned before close; aborting it");
        lease.broken = true; // whatever the server answers, start the next use afresh
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ =
                    tokio::time::timeout(Duration::from_secs(10), lease.ftp().abort(stream)).await;
            });
        }
    }
}

impl Writer {
    /// `STOR` for a new or rewritten file, `APPE` to continue one.
    async fn start(&mut self, offset: u64) -> FsResult<()> {
        let append = if self.append {
            true
        } else if offset == 0 {
            false
        } else if !self.truncate && self.pool.cfg.resume && Some(offset) == self.existing_size {
            true
        } else {
            return Err(FsError::Failure(
                "a remote FTP file can only be written from the start or continued at its end"
                    .into(),
            ));
        };
        if self.lease.is_none() {
            self.lease = Some(self.pool.lease().await?);
        }
        let pool = self.pool.clone();
        let lease = self.lease.as_mut().expect("leased above");
        let path = self.path.clone();
        let stream = if append {
            data!(&pool, lease, |f| f.append_with_stream(path.as_str()))?
        } else {
            data!(&pool, lease, |f| f.put_with_stream(path.as_str()))?
        };
        self.pos = if append {
            self.existing_size.unwrap_or(offset)
        } else {
            0
        };
        self.stream = Some(stream);
        Ok(())
    }

    async fn send(&mut self, data: &[u8]) -> FsResult<()> {
        let limit: Duration = self.pool.cfg.data_timeout.into();
        let stream = self.stream.as_mut().expect("started");
        match tokio::time::timeout(limit, stream.write_all(data)).await {
            Ok(Ok(())) => {
                self.pos += data.len() as u64;
                Ok(())
            }
            Ok(Err(e)) => {
                self.broke();
                Err(FsError::Failure(format!("remote upload: {e}")))
            }
            Err(_) => {
                self.broke();
                Err(FsError::Failure("the remote upload timed out".into()))
            }
        }
    }

    fn broke(&mut self) {
        self.failed = true;
        self.stream = None;
        if let Some(l) = self.lease.as_mut() {
            l.broken = true;
        }
        self.lease = None;
    }

    async fn write(&mut self, offset: u64, data: Vec<u8>) -> FsResult<()> {
        if self.failed {
            return Err(FsError::Failure("the upload already failed".into()));
        }
        if self.stream.is_none() {
            self.start(offset).await?;
        }
        if offset == self.pos {
            self.send(&data).await?;
            while let Some(entry) = self.pending.first_entry() {
                if *entry.key() != self.pos {
                    break;
                }
                let chunk = entry.remove();
                self.pending_bytes -= chunk.len();
                self.send(&chunk).await?;
            }
            Ok(())
        } else if offset > self.pos && self.pending_bytes + data.len() <= REORDER_LIMIT {
            self.pending_bytes += data.len();
            self.pending.insert(offset, data);
            Ok(())
        } else {
            self.failed = true;
            Err(FsError::Failure(
                "writes to a remote FTP file must come in order".into(),
            ))
        }
    }

    async fn close(mut self) -> FsResult<()> {
        if self.failed {
            return Err(FsError::Failure("the upload failed".into()));
        }
        if !self.pending.is_empty() {
            if let Some(stream) = self.stream.take()
                && let Some(lease) = self.lease.as_mut()
            {
                let _ = lease.ftp().abort(stream).await;
            }
            return Err(FsError::Failure(
                "the upload has a gap: some writes never arrived".into(),
            ));
        }
        if self.stream.is_none() {
            if !self.truncate {
                return Ok(()); // opened, never written: nothing to change
            }
            self.start(0).await?; // creates the empty file
        }
        let stream = self.stream.take().expect("started");
        let limit: Duration = self.pool.cfg.data_timeout.into();
        let res = tokio::time::timeout(limit, stream.finish()).await;
        let lease = self.lease.as_mut().expect("lease while streaming");
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(map_err(e, &mut lease.broken)),
            Err(_) => {
                lease.broken = true;
                return Err(FsError::Failure(
                    "the remote server did not confirm the upload".into(),
                ));
            }
        }
        self.pool.forget_listing(&parent(&self.path));
        if let Some(mtime) = self.mtime {
            drop(self.lease.take());
            let a = FileAttributes {
                mtime: Some(mtime),
                ..FileAttributes::empty()
            };
            self.pool.set_attrs(&self.path, &a).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mdtm_replies() {
        let t = parse_mdtm("213 20261219123456").unwrap();
        assert_eq!(mfmt_stamp(t), "20261219123456");
        assert_eq!(parse_mdtm("213 19700101000001.123"), Some(1));
        assert_eq!(parse_mdtm("20261219123456"), Some(t));
        assert_eq!(parse_mdtm("550 no such file"), None);
        assert_eq!(parse_mdtm("213 2026121912"), None);
        assert_eq!(parse_mdtm("213 20261319123456"), None);
    }

    #[test]
    fn mfmt_stamps() {
        assert_eq!(mfmt_stamp(0), "19700101000000");
        assert_eq!(mfmt_stamp(951_782_400), "20000229000000");
        assert_eq!(mfmt_stamp(1_700_000_000), "20231114221320");
    }

    #[test]
    fn list_lines() {
        let unix = parse_list_line(
            "-rw-r--r--    1 ftp      ftp          1234 Feb 03  2024 보고서.txt",
            ListFormat::Auto,
        )
        .unwrap();
        assert_eq!(unix.name(), "보고서.txt");
        assert_eq!(unix.size(), 1234);
        assert!(!unix.is_directory());
        let dir = parse_list_line(
            "drwxr-xr-x    2 ftp      ftp          4096 Jan 01 12:00 in box",
            ListFormat::Unix,
        )
        .unwrap();
        assert_eq!(dir.name(), "in box");
        assert!(dir.is_directory());
        // IIS in its default (MS-DOS) listing style.
        let iis = parse_list_line(
            "01-15-24  03:04PM       <DIR>          Folder",
            ListFormat::Auto,
        )
        .unwrap();
        assert!(iis.is_directory());
        assert_eq!(iis.name(), "Folder");
        let iis = parse_list_line(
            "01-15-24  03:04PM                 1234 a b.txt",
            ListFormat::Dos,
        )
        .unwrap();
        assert_eq!((iis.name(), iis.size()), ("a b.txt", 1234));
        assert!(parse_list_line("total 12", ListFormat::Auto).is_none());
    }

    #[test]
    fn cp949_names() {
        use suppaftp::Encoding;
        let enc = NameEncoding(encoding_for("cp949").unwrap());
        let bytes = enc.encode("보고서.txt").unwrap();
        assert_eq!(bytes.len(), 10);
        assert_eq!(enc.decode(&bytes), "보고서.txt");
        assert!(enc.encode("😀").is_err());
        assert!(enc.decode(&[0xff, 0xff]).contains('\u{FFFD}'));
    }
}
