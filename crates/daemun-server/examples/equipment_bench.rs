//! Load test for the equipment-log scenario (docs/LOADTEST.md).
//!
//! `serve`: N simulated equipment, each an implicit FTPS server (TLS from the first byte,
//! as on port 990) whose log file gets a few lines every interval and rolls over by size.
//! `tail`: U analysts, each its own SSH connection to Daemun, following equipment logs
//! through SFTP every interval and measuring how old each line is when it arrives.
//!
//! cargo run --release -p daemun-server --example equipment_bench -- serve --count 40 ...
//! cargo run --release -p daemun-server --example equipment_bench -- tail --users 15 ...

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls;

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn args() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut it = std::env::args().skip(2);
    while let Some(k) = it.next() {
        if let Some(k) = k.strip_prefix("--") {
            out.insert(k.to_string(), it.next().unwrap_or_default());
        }
    }
    out
}

fn arg<T: std::str::FromStr>(a: &HashMap<String, String>, k: &str, default: T) -> T {
    a.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64
}

#[tokio::main]
async fn main() -> Res<()> {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    let a = args();
    match cmd.as_str() {
        "serve" => serve(&a).await,
        "tail" => tail(&a).await,
        _ => {
            eprintln!("usage: equipment_bench serve|tail --key value ...");
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------
// Equipment: implicit FTPS servers and their log writers

/// What the equipment were asked, for the report every 10 s.
static CONNS: AtomicU64 = AtomicU64::new(0);
static RETRS: AtomicU64 = AtomicU64::new(0);
static ABORS: AtomicU64 = AtomicU64::new(0);
static STATS: AtomicU64 = AtomicU64::new(0);
static LISTS: AtomicU64 = AtomicU64::new(0);
static TLS_FULL: AtomicU64 = AtomicU64::new(0);
static TLS_RESUMED: AtomicU64 = AtomicU64::new(0);

fn count_handshake(kind: Option<rustls::HandshakeKind>) {
    match kind {
        Some(rustls::HandshakeKind::Resumed) => TLS_RESUMED.fetch_add(1, Ordering::Relaxed),
        _ => TLS_FULL.fetch_add(1, Ordering::Relaxed),
    };
}

struct Equip {
    root: PathBuf,
    mlst: bool,
}

async fn serve(a: &HashMap<String, String>) -> Res<()> {
    let count: usize = arg(a, "count", 40);
    let base: u16 = arg(a, "base-port", 20990);
    let dir = PathBuf::from(arg(a, "dir", "equip".to_string()));
    let interval = Duration::from_millis(arg(a, "interval-ms", 300));
    let lines: usize = arg(a, "lines", 3);
    let cap: u64 = arg::<u64>(a, "cap-kb", 2048) * 1024;
    let mlst = arg(a, "mlst", "on".to_string()) == "on";

    std::fs::create_dir_all(&dir)?;
    let ck = rcgen::generate_simple_self_signed(vec!["equip.local".to_string()])?;
    let der = ck.cert.der().to_vec();
    let pin = ring::digest::digest(&ring::digest::SHA256, &der)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    std::fs::write(dir.join("pin.txt"), &pin)?;
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    // ring, as the rest of Daemun uses (rustls marks it deprecated for lacking PQ).
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![der.into()], key)?;
    // Each real device keeps its own session cache; one shared by all needs room for all.
    let mut cfg = cfg;
    cfg.session_storage = rustls::server::ServerSessionMemoryCache::new(1 << 16);
    let acceptor = TlsAcceptor::from(Arc::new(cfg));

    for i in 0..count {
        let root = dir.join(format!("eq{i:03}"));
        std::fs::create_dir_all(&root)?;
        let equip = Arc::new(Equip {
            root: root.clone(),
            mlst,
        });
        let listener = TcpListener::bind(("127.0.0.1", base + i as u16)).await?;
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    continue;
                };
                let (acceptor, equip) = (acceptor.clone(), equip.clone());
                tokio::spawn(async move {
                    let _ = tcp.set_nodelay(true);
                    if let Ok(tls) = acceptor.accept(tcp).await {
                        let _ = session(tls, equip, acceptor).await;
                    }
                });
            }
        });
        tokio::spawn(writer(i, root, interval, lines, cap));
    }
    println!(
        "{count} equipment on 127.0.0.1:{base}..{}, pin {pin}",
        base as usize + count - 1
    );
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    tick.tick().await;
    loop {
        tick.tick().await;
        println!(
            "equipment: {} connections, {} RETR, {} ABOR, {} SIZE/MLST/MDTM, {} listings, TLS {} full {} resumed",
            CONNS.load(Ordering::Relaxed),
            RETRS.load(Ordering::Relaxed),
            ABORS.load(Ordering::Relaxed),
            STATS.load(Ordering::Relaxed),
            LISTS.load(Ordering::Relaxed),
            TLS_FULL.load(Ordering::Relaxed),
            TLS_RESUMED.load(Ordering::Relaxed)
        );
    }
}

/// Appends `lines` lines to `equip.log` every interval; past `cap` it becomes
/// `equip.log.1` (the previous one is dropped) and a new file starts.
async fn writer(id: usize, root: PathBuf, interval: Duration, lines: usize, cap: u64) {
    let path = root.join("equip.log");
    let mut seq: u64 = 0;
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if std::fs::metadata(&path).is_ok_and(|m| m.len() >= cap) {
            let _ = std::fs::rename(&path, root.join("equip.log.1"));
        }
        let mut buf = String::new();
        for _ in 0..lines {
            seq += 1;
            let t = now_us();
            buf.push_str(&format!(
                "EQ{id:03} seq={seq} t={t} level=INFO temp={}.{} pressure={} state=RUN msg=cycle step completed\n",
                20 + seq % 15,
                seq % 10,
                100 + seq % 37
            ));
        }
        let mut f = match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
        {
            Ok(f) => f,
            Err(_) => continue,
        };
        let _ = f.write_all(buf.as_bytes()).await;
    }
}

async fn reply<W: AsyncWrite + Unpin>(w: &mut W, s: &str) -> std::io::Result<()> {
    w.write_all(s.as_bytes()).await?;
    w.flush().await
}

fn resolve(equip: &Equip, cwd: &str, arg: &str) -> PathBuf {
    let p = if arg.starts_with('/') {
        arg.to_string()
    } else {
        format!("{cwd}/{arg}")
    };
    let mut out = equip.root.clone();
    for part in p
        .split('/')
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
    {
        out.push(part);
    }
    out
}

fn stamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let s = secs % 86_400;
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// One control connection. Data connections are TLS too, as an implicit FTPS server's are,
/// whether or not the client sent PBSZ/PROT.
async fn session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    equip: Arc<Equip>,
    acceptor: TlsAcceptor,
) -> std::io::Result<()> {
    let (r, mut w) = tokio::io::split(stream);
    let mut r = BufReader::new(r);
    CONNS.fetch_add(1, Ordering::Relaxed);
    reply(&mut w, "220 equipment FTP ready\r\n").await?;
    let mut cwd = "/".to_string();
    let mut pasv: Option<TcpListener> = None;
    let mut rest: u64 = 0;
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let l = line.trim_end();
        let (cmd, arg) = l.split_once(' ').unwrap_or((l, ""));
        match cmd.to_ascii_uppercase().as_str() {
            "RETR" => RETRS.fetch_add(1, Ordering::Relaxed),
            "ABOR" => ABORS.fetch_add(1, Ordering::Relaxed),
            "SIZE" | "MLST" | "MDTM" => STATS.fetch_add(1, Ordering::Relaxed),
            "LIST" | "MLSD" | "NLST" => LISTS.fetch_add(1, Ordering::Relaxed),
            _ => 0,
        };
        match cmd.to_ascii_uppercase().as_str() {
            "USER" => reply(&mut w, "331 password please\r\n").await?,
            "PASS" => reply(&mut w, "230 logged in\r\n").await?,
            "FEAT" => {
                let mut f = String::from(
                    "211-Features:\r\n SIZE\r\n MDTM\r\n REST STREAM\r\n EPSV\r\n PASV\r\n UTF8\r\n",
                );
                if equip.mlst {
                    f.push_str(" MLST size*;modify*;type*;\r\n");
                }
                f.push_str("211 End\r\n");
                reply(&mut w, &f).await?
            }
            "OPTS" | "TYPE" | "PBSZ" | "PROT" | "NOOP" | "MODE" | "STRU" => {
                reply(&mut w, "200 OK\r\n").await?
            }
            "SYST" => reply(&mut w, "215 UNIX Type: L8\r\n").await?,
            "PWD" => reply(&mut w, &format!("257 \"{cwd}\"\r\n")).await?,
            "CWD" => {
                cwd = if arg.starts_with('/') {
                    arg.to_string()
                } else {
                    format!("{}/{arg}", cwd.trim_end_matches('/'))
                };
                reply(&mut w, "250 OK\r\n").await?
            }
            "QUIT" => {
                reply(&mut w, "221 bye\r\n").await?;
                return Ok(());
            }
            "EPSV" | "PASV" => {
                let l = TcpListener::bind("127.0.0.1:0").await?;
                let port = l.local_addr()?.port();
                pasv = Some(l);
                if cmd.eq_ignore_ascii_case("EPSV") {
                    reply(
                        &mut w,
                        &format!("229 Entering Extended Passive Mode (|||{port}|)\r\n"),
                    )
                    .await?
                } else {
                    reply(
                        &mut w,
                        &format!(
                            "227 Entering Passive Mode (127,0,0,1,{},{})\r\n",
                            port >> 8,
                            port & 0xff
                        ),
                    )
                    .await?
                }
            }
            "REST" => {
                rest = arg.parse().unwrap_or(0);
                reply(&mut w, &format!("350 Restarting at {rest}\r\n")).await?
            }
            "SIZE" => match std::fs::metadata(resolve(&equip, &cwd, arg)) {
                Ok(m) if m.is_file() => reply(&mut w, &format!("213 {}\r\n", m.len())).await?,
                _ => reply(&mut w, "550 no such file\r\n").await?,
            },
            "MDTM" => match std::fs::metadata(resolve(&equip, &cwd, arg)) {
                Ok(m) => reply(&mut w, &format!("213 {}\r\n", stamp(m.modified()?))).await?,
                _ => reply(&mut w, "550 no such file\r\n").await?,
            },
            "MLST" if equip.mlst => match std::fs::metadata(resolve(&equip, &cwd, arg)) {
                Ok(m) => {
                    let kind = if m.is_dir() { "dir" } else { "file" };
                    reply(&mut w, &format!(
                        "250-Listing {arg}\r\n type={kind};size={};modify={}; {arg}\r\n250 End\r\n",
                        m.len(),
                        stamp(m.modified()?)
                    ))
                    .await?
                }
                _ => reply(&mut w, "550 no such file\r\n").await?,
            },
            "ABOR" => reply(&mut w, "225 No transfer to abort\r\n").await?,
            "RETR" | "LIST" | "MLSD" | "NLST" => {
                let Some(l) = pasv.take() else {
                    reply(&mut w, "425 use PASV first\r\n").await?;
                    continue;
                };
                let path = resolve(&equip, &cwd, arg);
                let body = if cmd.eq_ignore_ascii_case("RETR") {
                    let from = std::mem::take(&mut rest);
                    match tokio::fs::read(&path).await {
                        Ok(b) if b.len() as u64 >= from => b[from as usize..].to_vec(),
                        Ok(_) => Vec::new(),
                        Err(_) => {
                            reply(&mut w, "550 no such file\r\n").await?;
                            continue;
                        }
                    }
                } else {
                    let dir = if arg.is_empty() || arg.starts_with('-') {
                        resolve(&equip, &cwd, "")
                    } else {
                        path
                    };
                    let mut out = String::new();
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for e in rd.flatten() {
                            let m = e.metadata()?;
                            let name = e.file_name().to_string_lossy().to_string();
                            if cmd.eq_ignore_ascii_case("MLSD") {
                                let kind = if m.is_dir() { "dir" } else { "file" };
                                out.push_str(&format!(
                                    "type={kind};size={};modify={}; {name}\r\n",
                                    m.len(),
                                    stamp(m.modified()?)
                                ));
                            } else {
                                let d = if m.is_dir() { 'd' } else { '-' };
                                out.push_str(&format!(
                                    "{d}rw-r--r-- 1 eq eq {} Jan 01 00:00 {name}\r\n",
                                    m.len()
                                ));
                            }
                        }
                    }
                    out.into_bytes()
                };
                reply(&mut w, "150 opening data connection\r\n").await?;
                let accepted = tokio::time::timeout(Duration::from_secs(10), l.accept()).await;
                let Ok(Ok((tcp, _))) = accepted else {
                    reply(&mut w, "425 no data connection\r\n").await?;
                    continue;
                };
                let sent = async {
                    let mut tls = acceptor.accept(tcp).await?;
                    count_handshake(tls.get_ref().1.handshake_kind());
                    tls.write_all(&body).await?;
                    tls.shutdown().await
                }
                .await;
                match sent {
                    Ok(()) => reply(&mut w, "226 transfer complete\r\n").await?,
                    // The client hung up the data connection (an abort): a real server
                    // answers 426 now and 226 to the ABOR that follows.
                    Err(_) => {
                        reply(&mut w, "426 connection closed; transfer aborted\r\n").await?;
                        line.clear();
                        if r.read_line(&mut line).await? == 0 {
                            return Ok(());
                        }
                        if line.trim_end().eq_ignore_ascii_case("ABOR") {
                            reply(&mut w, "226 abort successful\r\n").await?;
                        } else {
                            reply(&mut w, "500 expected ABOR\r\n").await?;
                        }
                    }
                }
            }
            _ => reply(&mut w, "502 not implemented\r\n").await?,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Analysts: SFTP tails through Daemun

struct AcceptAny;

impl russh::client::Handler for AcceptAny {
    type Error = anyhow::Error;
    async fn check_server_key(
        &mut self,
        _key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

#[derive(Default)]
struct Stats {
    lines: AtomicU64,
    bytes: AtomicU64,
    gaps: AtomicU64,
    errors: AtomicU64,
    polls: AtomicU64,
    rotations: AtomicU64,
    /// Line ages (ms) and poll times (ms) since the last report.
    ages: std::sync::Mutex<Vec<u32>>,
    poll_ms: std::sync::Mutex<Vec<u32>>,
    last_error: std::sync::Mutex<String>,
}

fn pct(v: &mut [u32], p: f64) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p) as usize]
}

async fn tail(a: &HashMap<String, String>) -> Res<()> {
    let users: usize = arg(a, "users", 15);
    let first_user: usize = arg(a, "first-user", 1);
    let equipment: usize = arg(a, "equipment", 40);
    let per_user: usize = arg::<usize>(a, "per-user", 10).min(equipment);
    let port: u16 = arg(a, "port", 2222);
    let password = std::fs::read_to_string(arg(a, "password-file", "pw.txt".to_string()))?
        .trim()
        .to_string();
    let interval = Duration::from_millis(arg(a, "interval-ms", 300));
    let duration = Duration::from_secs(arg(a, "duration-s", 60));
    let report = Duration::from_secs(arg(a, "report-s", 10));
    let mode = arg(a, "mode", "reopen".to_string());
    let stats = Arc::new(Stats::default());

    let mut tasks = Vec::new();
    for u in 0..users {
        let name = format!("analyst{:02}", first_user + u);
        let cfg = Arc::new(russh::client::Config {
            inactivity_timeout: None,
            ..Default::default()
        });
        let mut ssh = russh::client::connect(cfg, ("127.0.0.1", port), AcceptAny).await?;
        if !ssh.authenticate_password(&name, &password).await?.success() {
            return Err(format!("{name}: login refused").into());
        }
        let ch = ssh.channel_open_session().await?;
        ch.request_subsystem(true, "sftp").await?;
        let sftp = Arc::new(russh_sftp::client::SftpSession::new(ch.into_stream()).await?);
        // User u watches `per_user` equipment starting at a spread offset: neighbours
        // overlap, so several people follow the same log.
        let start = u * equipment / users.max(1);
        for k in 0..per_user {
            let eq = (start + k) % equipment;
            let (sftp, stats, mode) = (sftp.clone(), stats.clone(), mode.clone());
            tasks.push(tokio::spawn(follow(sftp, eq, interval, stats, mode)));
        }
        tasks.push(tokio::spawn(async move {
            let _keep = ssh;
            std::future::pending::<()>().await;
        }));
    }
    println!(
        "{users} users x {per_user} equipment = {} tails every {} ms ({mode})",
        users * per_user,
        interval.as_millis()
    );

    let started = Instant::now();
    let mut last = (0u64, 0u64, Instant::now());
    println!(
        "{:>5} {:>8} {:>8} {:>9} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>5}",
        "t(s)",
        "lines/s",
        "KB/s",
        "polls/s",
        "p50",
        "p95",
        "p99",
        "max",
        "poll99",
        "gaps",
        "errors",
        "rot"
    );
    while started.elapsed() < duration {
        tokio::time::sleep(report).await;
        let lines = stats.lines.load(Ordering::Relaxed);
        let bytes = stats.bytes.load(Ordering::Relaxed);
        let polls = stats.polls.swap(0, Ordering::Relaxed);
        let dt = last.2.elapsed().as_secs_f64();
        let mut ages = std::mem::take(&mut *stats.ages.lock().unwrap());
        let mut pm = std::mem::take(&mut *stats.poll_ms.lock().unwrap());
        println!(
            "{:>5} {:>8.0} {:>8.1} {:>9.0} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>5}",
            started.elapsed().as_secs(),
            (lines - last.0) as f64 / dt,
            (bytes - last.1) as f64 / dt / 1024.0,
            polls as f64 / dt,
            pct(&mut ages, 0.50),
            pct(&mut ages, 0.95),
            pct(&mut ages, 0.99),
            ages.iter().max().copied().unwrap_or(0),
            pct(&mut pm, 0.99),
            stats.gaps.load(Ordering::Relaxed),
            stats.errors.load(Ordering::Relaxed),
            stats.rotations.load(Ordering::Relaxed),
        );
        let e = stats.last_error.lock().unwrap();
        if !e.is_empty() {
            println!("      last error: {e}");
        }
        drop(e);
        last = (lines, bytes, Instant::now());
    }
    println!(
        "total: {} lines, {} gaps, {} errors",
        stats.lines.load(Ordering::Relaxed),
        stats.gaps.load(Ordering::Relaxed),
        stats.errors.load(Ordering::Relaxed)
    );
    Ok(())
}

/// Follows one equipment log like `tail -F`: stat every interval, read what was added,
/// and after a rollover finish the old file (`equip.log.1`) before starting the new one.
async fn follow(
    sftp: Arc<russh_sftp::client::SftpSession>,
    eq: usize,
    interval: Duration,
    stats: Arc<Stats>,
    mode: String,
) {
    let dir = format!("/eq{eq:03}");
    let path = format!("{dir}/equip.log");
    let mut offset: u64 = 0;
    let mut first = true;
    let mut last_seq: Option<u64> = None;
    let mut partial = Vec::<u8>::new();
    let mut handle: Option<russh_sftp::client::fs::File> = None;
    // Readers start at random points of the interval, not in step with the writers.
    let phase = rand::random::<u64>() % interval.as_millis().max(1) as u64;
    tokio::time::sleep(Duration::from_millis(phase)).await;
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let t0 = Instant::now();
        let r: Res<()> = async {
            // Mid-rollover the file is briefly missing: look again next time, as `tail -F`.
            let size = match sftp.metadata(&path).await {
                Ok(m) => m.size.unwrap_or(0),
                Err(russh_sftp::client::error::Error::Status(st))
                    if st.status_code == russh_sftp::protocol::StatusCode::NoSuchFile =>
                {
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            };
            if first {
                // Start at the end, as `tail -f` does.
                offset = size;
                first = false;
                return Ok(());
            }
            if size < offset {
                // Rolled over: the rest of the old file is in equip.log.1.
                stats.rotations.fetch_add(1, Ordering::Relaxed);
                handle = None;
                let old = format!("{dir}/equip.log.1");
                let old_size = sftp.metadata(&old).await?.size.unwrap_or(0);
                if old_size > offset {
                    let data = read_range(&sftp, &old, offset, old_size).await?;
                    take_lines(&data, &mut partial, eq, &mut last_seq, &stats);
                }
                partial.clear();
                offset = 0;
            }
            if size > offset {
                let data = if mode == "handle" {
                    // One handle kept open, read on as the file grows.
                    if handle.is_none() {
                        handle = Some(sftp.open(&path).await?);
                    }
                    let f = handle.as_mut().expect("opened");
                    read_handle(f, offset, size).await?
                } else {
                    read_range(&sftp, &path, offset, size).await?
                };
                offset += data.len() as u64;
                take_lines(&data, &mut partial, eq, &mut last_seq, &stats);
            }
            Ok(())
        }
        .await;
        stats.polls.fetch_add(1, Ordering::Relaxed);
        stats
            .poll_ms
            .lock()
            .unwrap()
            .push(t0.elapsed().as_millis() as u32);
        if let Err(e) = r {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            *stats.last_error.lock().unwrap() = format!("eq{eq:03}: {e}");
            handle = None;
        }
    }
}

async fn read_range(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    from: u64,
    to: u64,
) -> Res<Vec<u8>> {
    let mut f = sftp.open(path).await?;
    let data = read_handle(&mut f, from, to).await?;
    f.shutdown().await?;
    Ok(data)
}

async fn read_handle(f: &mut russh_sftp::client::fs::File, from: u64, to: u64) -> Res<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    f.seek(std::io::SeekFrom::Start(from)).await?;
    let mut data = vec![0u8; (to - from) as usize];
    let mut got = 0;
    while got < data.len() {
        let n = f.read(&mut data[got..]).await?;
        if n == 0 {
            break;
        }
        got += n;
    }
    data.truncate(got);
    Ok(data)
}

fn take_lines(
    data: &[u8],
    partial: &mut Vec<u8>,
    eq: usize,
    last_seq: &mut Option<u64>,
    stats: &Stats,
) {
    stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
    partial.extend_from_slice(data);
    let now = now_us();
    let mut ages = Vec::new();
    while let Some(i) = partial.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = partial.drain(..=i).collect();
        let text = String::from_utf8_lossy(&line);
        let field = |k: &str| {
            text.split(' ')
                .find_map(|w| w.strip_prefix(k))
                .and_then(|v| v.trim().parse::<u64>().ok())
        };
        let (Some(seq), Some(t)) = (field("seq="), field("t=")) else {
            continue;
        };
        if !text.starts_with(&format!("EQ{eq:03} ")) {
            stats.gaps.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if let Some(prev) = *last_seq
            && seq != prev + 1
        {
            stats
                .gaps
                .fetch_add(seq.saturating_sub(prev + 1).max(1), Ordering::Relaxed);
        }
        *last_seq = Some(seq);
        ages.push((now.saturating_sub(t) / 1000) as u32);
        stats.lines.fetch_add(1, Ordering::Relaxed);
    }
    stats.ages.lock().unwrap().extend(ages);
}
