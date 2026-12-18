//! `daemun admin ...` for web console administrators. M5 owns this file.
//! Edits admins.toml directly; the running console rereads it on every login.

use std::io::BufRead;

use anyhow::bail;
use clap::{Args, Subcommand};
use daemun_core::admins::{AdminDb, validate_password};
use daemun_core::config::{Config, DataDir};

#[derive(Subcommand)]
pub enum Cmd {
    /// Add a web console administrator
    Add {
        name: String,
        /// Let this admin open the web terminal. The shell runs as the service account
        /// (LocalSystem), so this makes them a server administrator.
        #[arg(long)]
        terminal: bool,
        #[command(flatten)]
        pw: PasswordArgs,
    },
    /// Change an administrator's rights
    Set {
        name: String,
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
    fn read(&self) -> anyhow::Result<String> {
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
        validate_password(&pw)?;
        Ok(pw)
    }
}

pub fn run(dir: &DataDir, cmd: Cmd) -> anyhow::Result<()> {
    let path = dir.admins_file();
    let mut db = AdminDb::load(&path)?;
    match cmd {
        Cmd::Add { name, terminal, pw } => {
            if db.get(&name).is_some() {
                bail!("admin '{name}' already exists");
            }
            db.add(&name, &pw.read()?)?;
            db.set_terminal(&name, terminal)?;
            db.save(&path)?;
            println!("added admin '{name}'");
            if terminal {
                println!("'{name}' may open the web terminal (a LocalSystem shell)");
            }
        }
        Cmd::Set { name, terminal } => {
            let Some(terminal) = terminal else {
                bail!("nothing to change: give --terminal true|false");
            };
            db.set_terminal(&name, terminal)?;
            db.save(&path)?;
            let state = if terminal { "may" } else { "may no longer" };
            println!("'{name}' {state} open the web terminal");
        }
        Cmd::Passwd { name, pw } => {
            if db.get(&name).is_none() {
                bail!("no such admin '{name}'");
            }
            db.set_password(&name, &pw.read()?)?;
            db.save(&path)?;
            println!("password changed for admin '{name}'");
        }
        Cmd::Del { name } => {
            db.remove(&name)?;
            db.save(&path)?;
            println!("removed admin '{name}' (their console sessions stop working at once)");
        }
        Cmd::List => {
            if db.is_empty() {
                println!("no admins yet: add one with `daemun admin add <name>`");
            }
            for a in db.admins() {
                let rights = if a.terminal { "  terminal" } else { "" };
                println!("{}{rights}", a.name);
            }
        }
        Cmd::Url => {
            let web = Config::load_or_init(dir)?.web;
            if !web.enabled {
                bail!("the web console is disabled ([web].enabled = false)");
            }
            let scheme = if web.tls_cert.is_some() {
                "https"
            } else {
                "http"
            };
            println!("{scheme}://{}/", web.listen);
        }
    }
    Ok(())
}
