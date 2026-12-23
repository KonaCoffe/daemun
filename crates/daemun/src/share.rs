//! `daemun share ...` and `daemun quota ...`: through the running server when there is one;
//! otherwise by editing shares.toml, which the server reads when it starts.

use std::path::PathBuf;

use anyhow::bail;
use clap::Subcommand;
use daemun_core::api::{HealthState, NewShare, ShareHealth, ShareInfo, SharePatch, ShareSecrets};
use daemun_core::config::DataDir;
use daemun_core::ipc::{Request, Response};
use daemun_core::remote::{Opts, parse_opt};
use daemun_core::shares::{Share, ShareDb, ShareKind};
use daemun_core::size::ByteSize;
use daemun_core::users::{self, UserDb};

use crate::ctl::{call_ok, human_bytes};

#[derive(Subcommand)]
pub enum ShareCmd {
    /// Add a shared folder that accounts can mount: a local folder, a folder on an FTP,
    /// FTPS or SFTP server, or a folder an agent exports
    Add {
        name: String,
        /// A local folder or a UNC path (\\server\share\dir)
        #[arg(long, required_unless_present_any = ["ftp", "sftp", "agent"], conflicts_with_all = ["ftp", "sftp", "agent"])]
        path: Option<PathBuf>,
        /// An enrolled agent (with --export)
        #[arg(long, conflicts_with_all = ["ftp", "sftp", "user"], requires = "export")]
        agent: Option<String>,
        /// The agent's export to mount
        #[arg(long, requires = "agent")]
        export: Option<String>,
        /// An FTP server, host[:port]. FTPS (explicit TLS) unless --opt tls=implicit,
        /// explicit_if_available (plain FTP when the server has no TLS) or none
        #[arg(long, conflicts_with = "sftp", requires = "user")]
        ftp: Option<String>,
        /// An SFTP server, host[:port]
        #[arg(long, requires = "user")]
        sftp: Option<String>,
        /// The account on the remote server
        #[arg(long)]
        user: Option<String>,
        #[command(flatten)]
        secrets: SecretArgs,
        /// A remote option, key=value (repeatable; see docs/DESIGN.md §16.6, §16.7)
        #[arg(long = "opt", value_name = "KEY=VALUE")]
        opts: Vec<String>,
        /// Space limit for the whole share, e.g. 50GB
        #[arg(long)]
        quota: Option<ByteSize>,
        /// Let users create symbolic links inside this share
        #[arg(long)]
        allow_symlink_create: bool,
    },
    /// Change a share's folder, space limit, link setting, or remote options
    Set {
        name: String,
        #[arg(long)]
        path: Option<PathBuf>,
        #[command(flatten)]
        secrets: SecretArgs,
        /// A remote option, key=value; an empty value restores the default (repeatable)
        #[arg(long = "opt", value_name = "KEY=VALUE")]
        opts: Vec<String>,
        /// 0 removes the limit
        #[arg(long)]
        quota: Option<ByteSize>,
        #[arg(long)]
        allow_symlink_create: Option<bool>,
    },
    /// Remove a share
    Del {
        name: String,
        /// Also remove every account's mount of it
        #[arg(long)]
        force: bool,
    },
    /// List shares
    List,
    /// Check that the server can reach, list and write the share's folder
    Test { name: String },
    /// Trust an SFTP share's host key (SHA256:...) or an FTPS share's certificate
    /// (AB:CD:...), as `share test` showed it
    Trust { name: String, fingerprint: String },
    /// Connection state of remote shares: connected, failed (and why), next try
    Status {
        /// Only this share
        name: Option<String>,
        /// Keep watching and print each change
        #[arg(long)]
        watch: bool,
    },
    /// Close a remote share's connections and connect again now
    Reconnect { name: String },
}

#[derive(clap::Args)]
pub struct SecretArgs {
    /// Ask for the remote account's password
    #[arg(long, conflicts_with = "password_stdin")]
    password: bool,
    /// Read the remote account's password from the first line of standard input
    #[arg(long)]
    password_stdin: bool,
    /// An OpenSSH private key file to log in to an SFTP server with
    #[arg(long, value_name = "FILE")]
    key_file: Option<PathBuf>,
    /// Ask for the private key's passphrase
    #[arg(long)]
    key_passphrase: bool,
}

impl SecretArgs {
    fn read(self) -> anyhow::Result<ShareSecrets> {
        let password = if self.password {
            Some(rpassword::prompt_password("Remote password: ")?)
        } else if self.password_stdin {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            Some(line.trim_end_matches(['\r', '\n']).to_string())
        } else {
            None
        };
        let key = match self.key_file {
            Some(path) => Some(
                std::fs::read_to_string(&path)
                    .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?,
            ),
            None => None,
        };
        let key_passphrase = if self.key_passphrase {
            Some(rpassword::prompt_password("Key passphrase: ")?)
        } else {
            None
        };
        Ok(ShareSecrets {
            password,
            key,
            key_passphrase,
        })
    }
}

fn opt_table(opts: &[String]) -> anyhow::Result<toml::Table> {
    let mut table = toml::Table::new();
    for o in opts {
        let (k, v) = parse_opt(o).map_err(anyhow::Error::msg)?;
        table.insert(k, v);
    }
    Ok(table)
}

/// `host[:port]` into the option table.
fn split_host(addr: &str, table: &mut toml::Table) -> anyhow::Result<()> {
    let (host, port) = match addr.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.starts_with('[') => (
            h.trim_matches(['[', ']']),
            Some(
                p.parse::<u16>()
                    .map_err(|_| anyhow::anyhow!("bad port in '{addr}'"))?,
            ),
        ),
        _ => (addr, None),
    };
    table.insert("host".into(), host.into());
    if let Some(p) = port {
        table.insert("port".into(), i64::from(p).into());
    }
    Ok(())
}

fn remote_kind(
    ftp: Option<String>,
    sftp: Option<String>,
    user: Option<String>,
    opts: &[String],
) -> anyhow::Result<ShareKind> {
    let mut table = opt_table(opts)?;
    if let Some(u) = user {
        table.insert("user".into(), u.into());
    }
    Ok(match (ftp, sftp) {
        (Some(addr), _) => {
            split_host(&addr, &mut table)?;
            ShareKind::Ftp(Opts::from_table(table).map_err(anyhow::Error::msg)?)
        }
        (_, Some(addr)) => {
            split_host(&addr, &mut table)?;
            ShareKind::Sftp(Opts::from_table(table).map_err(anyhow::Error::msg)?)
        }
        _ => bail!("give --path, --ftp or --sftp"),
    })
}

#[derive(Subcommand)]
pub enum QuotaCmd {
    /// Recount the space used by every folder that has a limit
    Rescan,
}

pub fn run(dir: &DataDir, cmd: ShareCmd) -> anyhow::Result<()> {
    let mut next = None;
    let (req, done) = match cmd {
        ShareCmd::Status { name, watch } => return status(name.as_deref(), watch),
        ShareCmd::Reconnect { name } => {
            return match call_ok(Request::ShareReconnect { name: name.clone() })? {
                Some(Response::Health(h)) => {
                    println!("{}", health_line(&name, &h));
                    if h.state == HealthState::Connected {
                        Ok(())
                    } else {
                        bail!("'{name}' did not connect")
                    }
                }
                Some(other) => bail!("unexpected answer {other:?}"),
                None => bail!("the server is not running: remote shares connect when it does"),
            };
        }
        ShareCmd::List => (Request::ShareList, String::new()),
        ShareCmd::Add {
            name,
            path,
            agent,
            export,
            ftp,
            sftp,
            user,
            secrets,
            opts,
            quota,
            allow_symlink_create,
        } => {
            let kind = match (path, agent) {
                (Some(path), _) => {
                    if !opts.is_empty() {
                        bail!("--opt is for remote shares (--ftp, --sftp, --agent)");
                    }
                    ShareKind::Local { path }
                }
                (None, Some(agent)) => {
                    let mut table = opt_table(&opts)?;
                    table.insert("agent".into(), agent.into());
                    table.insert("export".into(), export.unwrap_or_default().into());
                    ShareKind::Agent(Opts::from_table(table).map_err(anyhow::Error::msg)?)
                }
                (None, None) => remote_kind(ftp, sftp, user, &opts)?,
            };
            if matches!(&kind, ShareKind::Sftp(f) if f.host_key.is_none()) {
                next = Some(format!(
                    "next: `daemun share test {name}` shows the server's host key; check it, then `daemun share trust {name} <SHA256:...>`"
                ));
            }
            let done = format!("added share '{name}'");
            (
                Request::ShareAdd {
                    share: NewShare {
                        name: name.clone(),
                        kind,
                        quota,
                        allow_symlink_create,
                        secrets: secrets.read()?,
                    },
                },
                done,
            )
        }
        ShareCmd::Set {
            name,
            path,
            secrets,
            opts,
            quota,
            allow_symlink_create,
        } => (
            Request::ShareUpdate {
                name: name.clone(),
                patch: SharePatch {
                    kind: path.map(|path| ShareKind::Local { path }),
                    opts: if opts.is_empty() {
                        None
                    } else {
                        Some(opt_table(&opts)?)
                    },
                    secrets: secrets.read()?,
                    quota,
                    allow_symlink_create,
                },
            },
            format!("updated share '{name}'"),
        ),
        ShareCmd::Trust { name, fingerprint } => (
            Request::ShareTrust {
                name: name.clone(),
                host_key: fingerprint,
            },
            format!("share '{name}' now trusts that fingerprint"),
        ),
        ShareCmd::Del { name, force } => (
            Request::ShareDel {
                name: name.clone(),
                force,
            },
            format!("removed share '{name}'"),
        ),
        ShareCmd::Test { name } => {
            let Some(Response::ShareTest(report)) =
                call_ok(Request::ShareTest { name: name.clone() })?
            else {
                bail!("no Daemun server is running: the test runs as the server's account");
            };
            for s in &report.steps {
                let mark = if s.ok { "ok  " } else { "FAIL" };
                match &s.message {
                    Some(m) => println!("{mark} {:<8} {m}", s.step),
                    None => println!("{mark} {}", s.step),
                }
            }
            if let Some(key) = &report.host_key
                && report.steps.iter().any(|s| s.step == "host key" && !s.ok)
            {
                println!(
                    "\nIf {key} is the server's key (ask its administrator), trust it with:\n  daemun share trust {name} {key}"
                );
            }
            if let Some(cert) = &report.certificate {
                println!(
                    "\nIf {cert} is the server's certificate (ask its administrator), trust it with:\n  daemun share trust {name} {cert}"
                );
            }
            if !report.ok {
                bail!("the share is not usable");
            }
            return Ok(());
        }
    };
    match call_ok(req.clone())? {
        Some(Response::Shares(list)) => print_shares(&list),
        Some(_) => println!("{done}"),
        None => {
            offline(dir, req)?;
            if !done.is_empty() {
                println!("{done} (server not running: shares.toml edited, read at next start)");
            }
        }
    }
    if let Some(next) = next {
        println!("{next}");
    }
    Ok(())
}

pub fn run_quota(cmd: QuotaCmd) -> anyhow::Result<()> {
    match cmd {
        QuotaCmd::Rescan => match call_ok(Request::QuotaRescan)? {
            Some(_) => println!("recounting in the background"),
            None => println!("server not running: usage is counted when it starts"),
        },
    }
    Ok(())
}

/// Applies the request to shares.toml (and users.toml for a forced delete) directly.
fn offline(dir: &DataDir, req: Request) -> anyhow::Result<()> {
    let path = dir.shares_file();
    let mut db = ShareDb::load(&path)?;
    let accounts = UserDb::load(&dir.users_file())?;
    match req {
        Request::ShareList => {
            let list: Vec<_> = db
                .shares()
                .iter()
                .map(|s| {
                    let (kind, has_password, has_key) = s.kind.redacted();
                    ShareInfo {
                        name: s.name.clone(),
                        kind,
                        quota: s.quota,
                        used: None,
                        allow_symlink_create: s.allow_symlink_create,
                        mounted_by: mounted_by(&accounts, &s.name),
                        has_password,
                        has_key,
                        health: None,
                    }
                })
                .collect();
            print_shares(&list);
            return Ok(());
        }
        Request::ShareAdd { share } => {
            let mut kind = normalize(share.kind)?;
            let secrets = share.secrets;
            kind.set_secrets(secrets.password, secrets.key, secrets.key_passphrase)?;
            db.add(Share {
                name: share.name,
                kind,
                quota: share.quota.filter(|q| q.0 > 0),
                allow_symlink_create: share.allow_symlink_create,
            })?
        }
        Request::ShareTrust { name, host_key } => db.get_mut(&name)?.kind.trust(&host_key)?,
        Request::ShareUpdate { name, patch } => {
            let s = db.get_mut(&name)?;
            if let Some(kind) = patch.kind {
                let mut kind = normalize(kind)?;
                if std::mem::discriminant(&kind) != std::mem::discriminant(&s.kind) {
                    bail!("a share cannot change its kind; add a new share instead");
                }
                kind.keep_secrets_from(&s.kind);
                s.kind = kind;
            }
            if let Some(opts) = &patch.opts {
                s.kind = s.kind.with_opts(opts)?;
            }
            let secrets = patch.secrets;
            s.kind
                .set_secrets(secrets.password, secrets.key, secrets.key_passphrase)?;
            if patch.quota.is_some() {
                s.quota = patch.quota.filter(|q| q.0 > 0);
            }
            if let Some(allow) = patch.allow_symlink_create {
                s.allow_symlink_create = allow;
            }
            s.check()?;
        }
        Request::ShareDel { name, force } => {
            let users = mounted_by(&accounts, &name);
            if !users.is_empty() && !force {
                bail!(
                    "share '{name}' is mounted by {}: remove those mounts first, or use --force",
                    users.join(", ")
                );
            }
            db.remove(&name)?;
            if !users.is_empty() {
                let mut accounts = accounts;
                accounts.unmount_share(&name);
                accounts.save(&dir.users_file())?;
            }
        }
        _ => unreachable!("only share requests reach here"),
    }
    db.save(&path)
}

fn normalize(kind: ShareKind) -> anyhow::Result<ShareKind> {
    Ok(match kind {
        ShareKind::Local { path } => ShareKind::Local {
            path: users::normalize_home(&path)?,
        },
        remote => remote,
    })
}

fn mounted_by(accounts: &UserDb, share: &str) -> Vec<String> {
    accounts
        .users()
        .iter()
        .filter(|u| u.mounts.iter().any(|m| m.share.eq_ignore_ascii_case(share)))
        .map(|u| u.name.clone())
        .collect()
}

fn print_shares(list: &[ShareInfo]) {
    println!(
        "{:<16} {:<20} {:<12} {:<20} LOCATION",
        "NAME", "QUOTA (USED)", "LINKS", "MOUNTED BY"
    );
    for s in list {
        let quota = match (s.quota, s.used) {
            (Some(q), Some(used)) => format!("{q} ({})", human_bytes(used)),
            (Some(q), None) => q.to_string(),
            (None, _) => "-".into(),
        };
        let links = if s.allow_symlink_create {
            "create"
        } else {
            "follow"
        };
        println!(
            "{:<16} {:<20} {:<12} {:<20} {}",
            s.name,
            quota,
            links,
            s.mounted_by.join(","),
            s.kind.describe()
        );
    }
}

fn when(unix: Option<u64>) -> String {
    let Some(t) = unix else { return "-".into() };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if t > now {
        format!("in {}s", t - now)
    } else {
        format!("{}s ago", now - t)
    }
}

fn health_line(name: &str, h: &ShareHealth) -> String {
    let state = match h.state {
        HealthState::Idle => "idle",
        HealthState::Connected => "connected",
        HealthState::Connecting => "connecting",
        HealthState::Failed => "failed",
        HealthState::NeedsTrust => "needs-trust",
        HealthState::Disabled => "disabled",
    };
    let mut line = format!("{name:<16} {state:<12} since {:<10}", when(h.since_unix));
    if h.checked_unix.is_some() {
        line.push_str(&format!(" answered {}", when(h.checked_unix)));
    }
    if h.next_try_unix.is_some() {
        line.push_str(&format!(" next try {}", when(h.next_try_unix)));
    }
    if let Some(e) = &h.error {
        line.push_str(&format!("\n{:16} {e}", ""));
    }
    line
}

/// `share status [--watch]`: the state of each remote share, from the running server.
fn status(only: Option<&str>, watch: bool) -> anyhow::Result<()> {
    let mut last: Vec<(String, ShareHealth)> = Vec::new();
    loop {
        let list = match call_ok(Request::ShareList)? {
            Some(Response::Shares(list)) => list,
            Some(other) => bail!("unexpected answer {other:?}"),
            None => {
                bail!("the server is not running: connection state is only known while it runs")
            }
        };
        let now: Vec<(String, ShareHealth)> = list
            .into_iter()
            .filter(|s| only.is_none_or(|n| s.name.eq_ignore_ascii_case(n)))
            .filter_map(|s| s.health.map(|h| (s.name, h)))
            .collect();
        if let Some(n) = only
            && now.is_empty()
            && last.is_empty()
        {
            bail!("no remote share '{n}'");
        }
        if !watch {
            if now.is_empty() {
                println!("no remote shares");
            }
            for (name, h) in &now {
                println!("{}", health_line(name, h));
            }
            return Ok(());
        }
        // Watching: print a share again only when its state or error changes.
        for (name, h) in &now {
            let seen = last
                .iter()
                .find(|(n, _)| n == name)
                .is_some_and(|(_, o)| o.state == h.state && o.error == h.error);
            if !seen {
                let stamp = chrono_like_now();
                println!("{stamp} {}", health_line(name, h));
            }
        }
        last = now;
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// Local time of day, HH:MM:SS, for `--watch` lines.
fn chrono_like_now() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // UTC: the CLI has no time zone crate; the console shows times in the same zone.
    format!("{:02}:{:02}:{:02}Z", t / 3600 % 24, t / 60 % 60, t % 60)
}
