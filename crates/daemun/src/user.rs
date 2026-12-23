//! `daemun user ...`: through the running server when there is one, so changes apply at
//! once; otherwise by editing users.toml, which the server reads when it starts.

use std::io::BufRead;
use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use daemun_core::api::{NewUser, SshKeyInfo, UserInfo, UserPatch};
use daemun_core::config::DataDir;
use daemun_core::ipc::{Request, Response};
use daemun_core::mountcsv::{self, ImportMode, ImportReport};
use daemun_core::perm::Perm;
use daemun_core::shares::ShareDb;
use daemun_core::size::ByteSize;
use daemun_core::sshkey;
use daemun_core::users::{self, Mount, UserDb};

use crate::ctl::call_ok;

#[derive(Subcommand)]
pub enum UserCmd {
    /// Add an account
    Add {
        name: String,
        /// Home directory; the account cannot see outside it
        #[arg(long)]
        home: PathBuf,
        /// r=read w=write d=delete/rename m=mkdir
        #[arg(long, default_value = "rwdm")]
        perm: Perm,
        /// Space limit for the home, e.g. 10GB
        #[arg(long)]
        quota: Option<ByteSize>,
        /// Allow a shell and commands over SSH. They run as the service's account
        /// (LocalSystem): only for people who may administer this server
        #[arg(long)]
        shell: bool,
        /// A public key file (.pub) the account may log in with; repeat for more
        #[arg(long = "key", value_name = "FILE")]
        keys: Vec<PathBuf>,
        /// Let only the keys log in, not the password
        #[arg(long, requires = "keys")]
        key_only: bool,
        #[command(flatten)]
        pw: PasswordArgs,
    },
    /// Change a password
    Passwd {
        name: String,
        #[command(flatten)]
        pw: PasswordArgs,
    },
    /// Change an account's home folder, permissions or space limit
    Set {
        name: String,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        perm: Option<Perm>,
        /// Space limit for the home, e.g. 10GB; 0 removes it
        #[arg(long)]
        quota: Option<ByteSize>,
        /// Allow or refuse a shell and commands over SSH (run as the service's account);
        /// false also ends the account's open sessions
        #[arg(long)]
        shell: Option<bool>,
        /// Agents the account may reach with `ssh -J`, comma-separated names or patterns
        /// (web-*); an empty value takes them all away
        #[arg(long, value_delimiter = ',', num_args = 0..)]
        agents: Option<Vec<String>>,
        /// Let only the account's keys log in, not its password
        #[arg(long)]
        key_only: Option<bool>,
    },
    /// Public keys the account may log in with
    #[command(subcommand)]
    Key(KeyCmd),
    /// Shared folders mounted into an account's tree
    #[command(subcommand)]
    Mount(MountCmd),
    /// Remove an account (its sessions are disconnected)
    Del { name: String },
    /// List accounts
    List,
    /// Allow the account to log in again
    Enable { name: String },
    /// Stop the account from logging in and disconnect its sessions
    Disable { name: String },
}

#[derive(Subcommand)]
pub enum KeyCmd {
    /// List an account's keys
    List { user: String },
    /// Add the keys of a .pub or authorized_keys file
    Add { user: String, file: PathBuf },
    /// Remove a key; the account's sessions are disconnected
    Del {
        user: String,
        /// As `key list` prints it (SHA256:...)
        fingerprint: String,
    },
}

#[derive(Subcommand)]
pub enum MountCmd {
    /// List an account's mounts
    List { user: String },
    /// Mount a shared folder at PATH, e.g. `daemun user mount add alice /공용 pub --perm r`
    Add {
        user: String,
        path: String,
        share: String,
        /// A folder inside the share to mount instead of all of it
        #[arg(long)]
        sub: Option<String>,
        /// Permissions on top of the account's own
        #[arg(long, default_value = "rwdm")]
        perm: Perm,
    },
    /// Change a mount: where it appears, which share, the sub-folder or permissions
    Set {
        user: String,
        path: String,
        /// New path in the account's tree
        #[arg(long = "path")]
        new_path: Option<String>,
        #[arg(long)]
        share: Option<String>,
        /// New sub-folder; `/` for the whole share
        #[arg(long)]
        sub: Option<String>,
        #[arg(long)]
        perm: Option<Perm>,
    },
    /// Remove a mount
    Del { user: String, path: String },
    /// Mount from a CSV file: user,path,share,sub,perm (UTF-8 or CP949). Every row is
    /// checked first; if any is wrong, nothing changes
    Import {
        file: PathBuf,
        /// Each account in the file gets exactly the file's mounts (others are removed)
        #[arg(long)]
        replace: bool,
        /// Only show what would change
        #[arg(long)]
        dry_run: bool,
    },
    /// Write mounts as CSV to standard output (UTF-8 with BOM, opens in Excel)
    Export {
        /// Only this account
        #[arg(long)]
        user: Option<String>,
    },
}

#[derive(Args)]
pub struct PasswordArgs {
    /// Read the password from the first line of stdin instead of prompting
    #[arg(long)]
    password_stdin: bool,
}

impl PasswordArgs {
    fn read(&self, name: &str) -> anyhow::Result<String> {
        let pw = if self.password_stdin {
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            line.trim_end_matches(['\r', '\n']).to_string()
        } else {
            let first = rpassword::prompt_password("Password: ")?;
            if rpassword::prompt_password("Repeat:   ")? != first {
                bail!("passwords do not match");
            }
            first
        };
        users::validate_password(name, &pw)?;
        Ok(pw)
    }
}

pub fn run(dir: &DataDir, cmd: UserCmd) -> anyhow::Result<()> {
    let (req, done) = match cmd {
        UserCmd::List => (Request::UserList, String::new()),
        UserCmd::Add {
            name,
            home,
            perm,
            quota,
            shell,
            keys,
            key_only,
            pw,
        } => {
            let home = users::normalize_home(&home)?;
            let mut lines = Vec::new();
            for file in &keys {
                lines.extend(read_keys(file)?);
            }
            let user = NewUser {
                name: name.clone(),
                password: pw.read(&name)?,
                home,
                perm,
                shell,
                quota,
                mounts: Vec::new(),
                agents: Vec::new(),
                keys: lines,
                key_only,
            };
            (Request::UserAdd { user }, format!("added '{name}'"))
        }
        UserCmd::Passwd { name, pw } => {
            let patch = UserPatch {
                password: Some(pw.read(&name)?),
                ..Default::default()
            };
            (
                Request::UserUpdate {
                    name: name.clone(),
                    patch,
                },
                format!("password changed for '{name}'"),
            )
        }
        UserCmd::Set {
            name,
            home,
            perm,
            quota,
            shell,
            agents,
            key_only,
        } => {
            let home = home.map(|h| users::normalize_home(&h)).transpose()?;
            let agents = agents.map(|a| a.into_iter().filter(|s| !s.is_empty()).collect());
            let patch = UserPatch {
                home,
                perm,
                quota,
                shell,
                agents,
                key_only,
                ..Default::default()
            };
            (
                Request::UserUpdate {
                    name: name.clone(),
                    patch,
                },
                format!("updated '{name}'"),
            )
        }
        UserCmd::Enable { name } => {
            let patch = UserPatch {
                enabled: Some(true),
                ..Default::default()
            };
            (
                Request::UserUpdate {
                    name: name.clone(),
                    patch,
                },
                format!("enabled '{name}'"),
            )
        }
        UserCmd::Disable { name } => {
            let patch = UserPatch {
                enabled: Some(false),
                ..Default::default()
            };
            (
                Request::UserUpdate {
                    name: name.clone(),
                    patch,
                },
                format!("disabled '{name}'"),
            )
        }
        UserCmd::Del { name } => (
            Request::UserDel { name: name.clone() },
            format!("removed '{name}'"),
        ),
        UserCmd::Key(cmd) => return run_key(dir, cmd),
        UserCmd::Mount(cmd) => return run_mount(dir, cmd),
    };

    send(dir, req, &done)
}

fn send(dir: &DataDir, req: Request, done: &str) -> anyhow::Result<()> {
    match call_ok(req.clone())? {
        Some(Response::Users(list)) => print_users(&list),
        Some(_) => println!("{done}"),
        None => {
            offline(dir, req)?;
            if !done.is_empty() {
                println!("{done} (server not running: users.toml edited, read at next start)");
            }
        }
    }
    Ok(())
}

/// Applies the request to users.toml directly.
fn offline(dir: &DataDir, req: Request) -> anyhow::Result<()> {
    let path = dir.users_file();
    let mut db = UserDb::load(&path)?;
    match req {
        Request::UserList => {
            print_users(&offline_list(&db));
            return Ok(());
        }
        Request::UserAdd { user } => {
            db.add(&user.name, &user.password, user.home, user.perm)?;
            db.set_shell(&user.name, user.shell)?;
            db.set_quota(&user.name, user.quota.filter(|q| q.0 > 0))?;
            db.set_agents(&user.name, &user.agents)?;
            db.set_keys(&user.name, &user.keys)?;
            db.set_key_only(&user.name, user.key_only)?;
        }
        Request::UserUpdate { name, patch } => {
            if let Some(pw) = patch.password {
                db.set_password(&name, &pw)?;
            }
            if let Some(home) = patch.home {
                db.set_home(&name, home)?;
            }
            if let Some(perm) = patch.perm {
                db.set_perm(&name, perm)?;
            }
            if let Some(enabled) = patch.enabled {
                db.set_enabled(&name, enabled)?;
            }
            if let Some(shell) = patch.shell {
                db.set_shell(&name, shell)?;
            }
            if let Some(agents) = &patch.agents {
                db.set_agents(&name, agents)?;
            }
            if patch.key_only == Some(false) {
                db.set_key_only(&name, false)?;
            }
            if let Some(keys) = &patch.keys {
                db.set_keys(&name, keys)?;
            }
            if patch.key_only == Some(true) {
                db.set_key_only(&name, true)?;
            }
            if patch.quota.is_some() {
                db.set_quota(&name, patch.quota.filter(|q| q.0 > 0))?;
            }
        }
        Request::UserDel { name } => db.remove(&name)?,
        Request::UserMounts { name, mounts } => {
            let shares = ShareDb::load(&dir.shares_file())?;
            if let Some(m) = mounts.iter().find(|m| shares.get(&m.share).is_none()) {
                bail!("share '{}' does not exist", m.share);
            }
            db.set_mounts(&name, &mounts)?;
        }
        _ => unreachable!("only user requests reach here"),
    }
    db.save(&path)
}

fn offline_list(db: &UserDb) -> Vec<UserInfo> {
    db.users()
        .iter()
        .map(|u| UserInfo {
            name: u.name.clone(),
            home: u.home.clone(),
            perm: u.perm,
            enabled: u.enabled,
            shell: u.shell,
            quota: u.quota,
            used: None,
            mounts: u.mounts.clone(),
            agents: u.agents.clone(),
            keys: SshKeyInfo::list(&u.keys),
            key_only: u.key_only,
        })
        .collect()
}

/// The keys of a .pub or authorized_keys file, one a line.
fn read_keys(file: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let lines: Vec<String> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    if lines.is_empty() {
        bail!("no key in {}", file.display());
    }
    sshkey::normalize(&lines).with_context(|| file.display().to_string())
}

fn run_key(dir: &DataDir, cmd: KeyCmd) -> anyhow::Result<()> {
    let lines = |user: &str| -> anyhow::Result<Vec<SshKeyInfo>> { Ok(account(dir, user)?.keys) };
    let (user, keys, done) = match cmd {
        KeyCmd::List { user } => {
            for k in lines(&user)? {
                let mut parts = k.line.splitn(3, ' ');
                let kind = parts.next().unwrap_or_default();
                let comment = parts.nth(1).unwrap_or_default();
                println!("{}  {kind}  {comment}", k.fingerprint);
            }
            return Ok(());
        }
        KeyCmd::Add { user, file } => {
            let mut keys: Vec<String> = lines(&user)?.into_iter().map(|k| k.line).collect();
            let new = read_keys(&file)?;
            let done = format!("added {} key(s) to '{user}'", new.len());
            keys.extend(new);
            (user, keys, done)
        }
        KeyCmd::Del { user, fingerprint } => {
            let mut keys = lines(&user)?;
            let before = keys.len();
            keys.retain(|k| k.fingerprint != fingerprint);
            if keys.len() == before {
                bail!("'{user}' has no key {fingerprint}");
            }
            let done = format!("removed the key from '{user}'");
            (user, keys.into_iter().map(|k| k.line).collect(), done)
        }
    };
    let patch = UserPatch {
        keys: Some(keys),
        ..Default::default()
    };
    send(dir, Request::UserUpdate { name: user, patch }, &done)
}

/// The account as it is, from the server or users.toml.
fn account(dir: &DataDir, user: &str) -> anyhow::Result<UserInfo> {
    let list = match call_ok(Request::UserList)? {
        Some(Response::Users(list)) => list,
        _ => offline_list(&UserDb::load(&dir.users_file())?),
    };
    list.into_iter()
        .find(|u| u.name.eq_ignore_ascii_case(user))
        .ok_or_else(|| anyhow::anyhow!("no such user '{user}'"))
}

fn current_mounts(dir: &DataDir, user: &str) -> anyhow::Result<Vec<Mount>> {
    Ok(account(dir, user)?.mounts)
}

fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        daemun_core::vfs::split(p.as_bytes())
            .map(|v| daemun_core::vfs::join(&v).to_lowercase())
            .unwrap_or_else(|_| p.to_lowercase())
    };
    norm(a) == norm(b)
}

fn run_mount(dir: &DataDir, cmd: MountCmd) -> anyhow::Result<()> {
    let (user, mounts, done) = match cmd {
        MountCmd::Import {
            file,
            replace,
            dry_run,
        } => return import_mounts(dir, &file, replace, dry_run),
        MountCmd::Export { user } => {
            let csv = match call_ok(Request::MountExport { user: user.clone() })? {
                Some(Response::Text(csv)) => csv,
                Some(other) => bail!("unexpected answer {other:?}"),
                None => {
                    let db = UserDb::load(&dir.users_file())?;
                    if let Some(u) = &user
                        && db.get(u).is_none()
                    {
                        bail!("no such user '{u}'");
                    }
                    mountcsv::export(&db, user.as_deref())
                }
            };
            use std::io::Write;
            std::io::stdout().write_all(csv.as_bytes())?;
            return Ok(());
        }
        MountCmd::List { user } => {
            let mounts = current_mounts(dir, &user)?;
            println!("{:<24} {:<16} {:<5} SUB", "PATH", "SHARE", "PERM");
            for m in mounts {
                println!(
                    "{:<24} {:<16} {:<5} {}",
                    m.path,
                    m.share,
                    m.perm.to_string(),
                    m.sub.as_deref().unwrap_or("")
                );
            }
            return Ok(());
        }
        MountCmd::Add {
            user,
            path,
            share,
            sub,
            perm,
        } => {
            let mut mounts = current_mounts(dir, &user)?;
            mounts.push(Mount {
                path: path.clone(),
                share: share.clone(),
                sub,
                perm,
            });
            (user, mounts, format!("mounted '{share}' at {path}"))
        }
        MountCmd::Set {
            user,
            path,
            new_path,
            share,
            sub,
            perm,
        } => {
            let mut mounts = current_mounts(dir, &user)?;
            let m = mounts
                .iter_mut()
                .find(|m| same_path(&m.path, &path))
                .ok_or_else(|| anyhow::anyhow!("'{user}' has no mount at {path}"))?;
            if let Some(p) = new_path {
                m.path = p;
            }
            if let Some(s) = share {
                m.share = s;
            }
            if let Some(s) = sub {
                m.sub = (s != "/").then_some(s);
            }
            if let Some(p) = perm {
                m.perm = p;
            }
            (user, mounts, format!("changed the mount at {path}"))
        }
        MountCmd::Del { user, path } => {
            let mut mounts = current_mounts(dir, &user)?;
            let before = mounts.len();
            mounts.retain(|m| !same_path(&m.path, &path));
            if mounts.len() == before {
                bail!("'{user}' has no mount at {path}");
            }
            (user, mounts, format!("removed the mount at {path}"))
        }
    };
    send(dir, Request::UserMounts { name: user, mounts }, &done)
}

fn print_users(list: &[UserInfo]) {
    println!(
        "{:<20} {:<5} {:<8} {:<6} {:<20} {:<7} HOME",
        "NAME", "PERM", "ENABLED", "SHELL", "QUOTA (USED)", "MOUNTS"
    );
    for u in list {
        let quota = match (u.quota, u.used) {
            (Some(q), Some(used)) => format!("{q} ({})", crate::ctl::human_bytes(used)),
            (Some(q), None) => q.to_string(),
            (None, _) => "-".into(),
        };
        println!(
            "{:<20} {:<5} {:<8} {:<6} {:<20} {:<7} {}",
            u.name,
            u.perm.to_string(),
            u.enabled,
            if u.shell { "yes" } else { "-" },
            quota,
            u.mounts.len(),
            u.home.display()
        );
    }
}

fn import_mounts(
    dir: &DataDir,
    file: &std::path::Path,
    replace: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    let bytes =
        std::fs::read(file).map_err(|e| anyhow::anyhow!("cannot read {}: {e}", file.display()))?;
    let (csv, encoding) = mountcsv::decode(&bytes);
    let mode = if replace {
        ImportMode::Replace
    } else {
        ImportMode::Merge
    };
    let import = daemun_core::api::MountImport {
        csv,
        encoding: encoding.to_string(),
        mode,
        dry_run,
    };
    let (report, offline) = match call_ok(Request::MountImport {
        import: import.clone(),
    })? {
        Some(Response::MountImport(r)) => (r, false),
        Some(other) => bail!("unexpected answer {other:?}"),
        None => (import_offline(dir, &import)?, true),
    };
    print_import(&report);
    if !report.errors.is_empty() {
        bail!(
            "{} row(s) are wrong; nothing was changed",
            report.errors.len()
        );
    }
    if report.applied {
        let n = report.changes.len();
        if offline {
            println!(
                "applied to {n} account(s) (server not running: users.toml edited, read at next start)"
            );
        } else {
            println!("applied to {n} account(s)");
        }
    } else if !report.changes.is_empty() {
        println!("dry run: nothing changed; run again without --dry-run to apply");
    }
    Ok(())
}

fn import_offline(
    dir: &DataDir,
    import: &daemun_core::api::MountImport,
) -> anyhow::Result<ImportReport> {
    let path = dir.users_file();
    let mut db = UserDb::load(&path)?;
    let shares = ShareDb::load(&dir.shares_file())?;
    let plan = mountcsv::plan(&import.csv, &import.encoding, import.mode, &db, |n| {
        shares.get(n).map(|s| s.name.clone())
    });
    let mut report = plan.report;
    if import.dry_run || !report.errors.is_empty() || plan.mounts.is_empty() {
        return Ok(report);
    }
    for (user, mounts) in &plan.mounts {
        db.set_mounts(user, mounts)?;
    }
    db.save(&path)?;
    report.applied = true;
    Ok(report)
}

fn print_import(r: &ImportReport) {
    println!("{} row(s) read as {}", r.rows, r.encoding);
    for e in &r.errors {
        println!("  line {}: {}", e.line, e.message);
    }
    let show = |m: &Mount| {
        let sub = m
            .sub
            .as_deref()
            .map(|s| format!(" {s}"))
            .unwrap_or_default();
        format!("{} -> {}{sub} ({})", m.path, m.share, m.perm)
    };
    for c in &r.changes {
        println!("{}", c.user);
        for m in &c.added {
            println!("  + {}", show(m));
        }
        for m in &c.changed {
            println!("  ~ {}", show(m));
        }
        for m in &c.removed {
            println!("  - {}", show(m));
        }
    }
    if r.errors.is_empty() && r.changes.is_empty() {
        println!("nothing to change");
    }
}
