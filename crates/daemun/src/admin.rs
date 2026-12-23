//! `daemun admin ...` for web console administrators. M5 owns this file.
//! Through the running server when there is one; otherwise by editing admins.toml.

use std::io::BufRead;

use anyhow::bail;
use clap::{Args, Subcommand};
use daemun_core::admins::AdminDb;
use daemun_core::api::{AdminInfo, AdminPatch, NewAdmin};
use daemun_core::config::{Config, DataDir};
use daemun_core::ipc::{Request, Response};
use daemun_core::setup;
use daemun_core::users::validate_password;

use crate::ctl::call_ok;

#[derive(Subcommand)]
pub enum Cmd {
    /// Add a web console administrator
    Add {
        name: String,
        /// Make this admin a server administrator: they may hand out home folders and
        /// shells, manage administrators, and change the firewall and the console's address
        #[arg(long)]
        server: bool,
        /// Let this admin open the web terminal, once `daemun web terminal on` allows it. The
        /// shell runs as the service account (LocalSystem), so this makes them a server
        /// administrator too
        #[arg(long)]
        terminal: bool,
        #[command(flatten)]
        pw: PasswordArgs,
    },
    /// Change an administrator's rights
    Set {
        name: String,
        /// The server administrator right; taking it away takes the web terminal away too
        #[arg(long, action = clap::ArgAction::Set)]
        server: Option<bool>,
        /// Allow the web terminal (a LocalSystem shell on this server). Turning it off
        /// closes their open terminals within seconds.
        #[arg(long, action = clap::ArgAction::Set)]
        terminal: Option<bool>,
    },
    /// Change an administrator's password
    Passwd {
        name: String,
        #[command(flatten)]
        pw: PasswordArgs,
    },
    /// Remove an administrator
    Del { name: String },
    /// List administrators
    List,
    /// Print a one-time code that makes the first administrator at the web console's first
    /// login; it works for an hour, and only while there is no administrator
    SetupCode,
    /// Print the web console address
    Url,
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
        validate_password(name, &pw)?;
        Ok(pw)
    }
}

/// Through the running server, or on admins.toml when none runs.
fn send(dir: &DataDir, req: Request) -> anyhow::Result<()> {
    if call_ok(req.clone())?.is_some() {
        return Ok(());
    }
    let path = dir.admins_file();
    let mut db = AdminDb::load(&path)?;
    match req {
        Request::AdminAdd { admin } => {
            db.add(&admin.name, &admin.password)?;
            db.set_rights(&admin.name, Some(admin.server), Some(admin.terminal))?;
        }
        Request::AdminUpdate { name, patch } => {
            if let Some(pw) = &patch.password {
                db.set_password(&name, pw)?;
            }
            db.set_rights(&name, patch.server, patch.terminal)?;
        }
        Request::AdminDel { name } => db.remove(&name)?,
        _ => unreachable!("only changes to administrators reach here"),
    }
    db.save(&path)?;
    if !db.is_empty() {
        setup::clear(dir);
    }
    Ok(())
}

fn list(dir: &DataDir) -> anyhow::Result<Vec<AdminInfo>> {
    match call_ok(Request::AdminList)? {
        Some(Response::Admins(list)) => Ok(list),
        Some(other) => bail!("unexpected answer {other:?}"),
        None => Ok(AdminDb::load(&dir.admins_file())?
            .admins()
            .iter()
            .map(|a| AdminInfo {
                name: a.name.clone(),
                server: a.is_server_admin(),
                terminal: a.terminal,
            })
            .collect()),
    }
}

/// Before the password is asked for.
fn exists(dir: &DataDir, name: &str) -> anyhow::Result<bool> {
    Ok(list(dir)?.iter().any(|a| a.name.eq_ignore_ascii_case(name)))
}

fn url(dir: &DataDir) -> anyhow::Result<String> {
    let web = Config::load_or_init(dir)?.web;
    if !web.enabled {
        bail!("the web console is disabled ([web].enabled = false)");
    }
    let scheme = if web.tls_cert.is_some() {
        "https"
    } else {
        "http"
    };
    Ok(format!("{scheme}://{}/", web.listen))
}

pub fn run(dir: &DataDir, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Add {
            name,
            server,
            terminal,
            pw,
        } => {
            if exists(dir, &name)? {
                bail!("administrator '{name}' already exists");
            }
            let admin = NewAdmin {
                password: pw.read(&name)?,
                name: name.clone(),
                server,
                terminal,
            };
            send(dir, Request::AdminAdd { admin })?;
            println!("added admin '{name}'");
            if terminal {
                println!("'{name}' may open the web terminal (a LocalSystem shell)");
            }
        }
        Cmd::Set {
            name,
            server,
            terminal,
        } => {
            if server.is_none() && terminal.is_none() {
                bail!("nothing to change: give --server or --terminal true|false");
            }
            if server == Some(false) && terminal == Some(true) {
                bail!("the web terminal right includes the server administrator right");
            }
            let patch = AdminPatch {
                server,
                terminal,
                ..Default::default()
            };
            send(
                dir,
                Request::AdminUpdate {
                    name: name.clone(),
                    patch,
                },
            )?;
            println!("updated admin '{name}'");
        }
        Cmd::Passwd { name, pw } => {
            if !exists(dir, &name)? {
                bail!("no such administrator '{name}'");
            }
            let patch = AdminPatch {
                password: Some(pw.read(&name)?),
                ..Default::default()
            };
            send(
                dir,
                Request::AdminUpdate {
                    name: name.clone(),
                    patch,
                },
            )?;
            println!("password changed for admin '{name}'");
        }
        Cmd::Del { name } => {
            send(dir, Request::AdminDel { name: name.clone() })?;
            println!("removed admin '{name}' (their console sessions stop working at once)");
        }
        Cmd::List => {
            let admins = list(dir)?;
            if admins.is_empty() {
                println!(
                    "no admins yet: open the web console with the code of \
                     `daemun admin setup-code`, or use `daemun admin add <name>`"
                );
            }
            for a in admins {
                let server = if a.server { "  server" } else { "" };
                let terminal = if a.terminal { "  terminal" } else { "" };
                println!("{}{server}{terminal}", a.name);
            }
        }
        Cmd::SetupCode => {
            let code = setup::issue(dir)?;
            println!("{code}");
            // The code alone on standard output, for setup.exe and scripts.
            match url(dir) {
                Ok(url) => eprintln!(
                    "open {url} within an hour and enter the code to make the first administrator"
                ),
                Err(e) => eprintln!("{e:#}"),
            }
        }
        Cmd::Url => println!("{}", url(dir)?),
    }
    Ok(())
}
