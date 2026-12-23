//! `daemun port ...`, `daemun firewall ...` and `daemun gate ...`.
//!
//! With a server running they go through the control pipe, so the server does the work
//! (all five steps of a port change). Without one, `port set` and `firewall` act on
//! config.toml and the firewall directly.

use anyhow::{Context, bail};
use clap::Subcommand;
use daemun_core::api::{AdminError, FirewallPatch, FirewallState, Status};
use daemun_core::config::{Config, DataDir, PRIVATE_NETWORKS, check_remote};
use daemun_core::firewall::{self, FirewallRule, SyncOutcome};
use daemun_core::ipc::{Request, Response};

use crate::ctl;

#[derive(Subcommand)]
pub enum PortCmd {
    Get,
    /// Change the port while running; sessions on the old port keep going
    Set {
        port: u16,
        /// Leave the firewall rule alone
        #[arg(long)]
        no_firewall: bool,
    },
}

#[derive(Subcommand)]
pub enum FirewallCmd {
    /// Make the rule match the current port (idempotent)
    Sync,
    /// Change who may connect, or whether Daemun keeps a rule at all
    Set {
        /// `any`, or addresses, prefixes (10.0.0.0/8) and ranges (10.0.0.1-10.0.0.9),
        /// comma-separated; `private` for the private networks (the default)
        #[arg(long)]
        remote: Option<String>,
        /// Keep the rule in step with the settings; false removes it
        #[arg(long, action = clap::ArgAction::Set)]
        manage: Option<bool>,
    },
    Remove,
}

pub fn run_port(dir: &DataDir, cmd: PortCmd) -> anyhow::Result<()> {
    match cmd {
        PortCmd::Get => match server_status()? {
            Some(status) => println!("{}", status.port),
            None => {
                let cfg = Config::load_or_init(dir)?;
                println!("{} (server not running)", cfg.server.port);
            }
        },
        PortCmd::Set { port, no_firewall } => {
            if port == 0 {
                bail!("port must be 1-65535");
            }
            let req = Request::SetPort {
                port,
                firewall: !no_firewall,
            };
            match ctl::call(req)? {
                Some(resp) => {
                    expect_ok(resp)?;
                    println!("port changed to {port}; sessions on the old port keep running");
                }
                None => set_port_offline(dir, port, !no_firewall)?,
            }
        }
    }
    Ok(())
}

pub fn run_firewall(dir: &DataDir, cmd: FirewallCmd) -> anyhow::Result<()> {
    match cmd {
        FirewallCmd::Sync => {
            match ctl::call(Request::FirewallSync)? {
                Some(Response::Error(AdminError::Forbidden(_))) => {
                    // The server may not change rules (virtual account): do it from this
                    // (elevated) shell instead, for the port the server listens on.
                    let port = server_status()?.map(|s| s.port);
                    sync_locally(dir, port)?;
                }
                Some(resp) => {
                    expect_ok(resp)?;
                    println!("firewall rule synced by the server");
                }
                None => sync_locally(dir, None)?,
            }
            print_state(dir)?;
        }
        FirewallCmd::Set { remote, manage } => {
            if remote.is_none() && manage.is_none() {
                bail!("nothing to change: give --remote or --manage");
            }
            let remote = match remote.as_deref() {
                Some("private") => Some(PRIVATE_NETWORKS.to_string()),
                Some(r) => Some(check_remote(r)?),
                None => None,
            };
            let patch = FirewallPatch { manage, remote };
            if let Some(resp) = ctl::call(Request::FirewallSet {
                patch: patch.clone(),
            })? {
                expect_ok(resp)?;
            } else {
                let mut cfg = Config::load_or_init(dir)?;
                cfg.firewall.remote = patch.remote.unwrap_or(cfg.firewall.remote);
                cfg.firewall.manage = manage.unwrap_or(cfg.firewall.manage);
                cfg.save(dir)?;
                if cfg.firewall.manage {
                    sync_rule(&cfg, cfg.server.port)?;
                } else if manage == Some(false) {
                    firewall::system().remove(&cfg.firewall.rule_name)?;
                }
            }
            let cfg = Config::load_or_init(dir)?;
            if cfg.firewall.manage {
                println!("connections are let in from: {}", cfg.firewall.remote);
            } else {
                println!(
                    "Daemun keeps no firewall rule; with --manage true it would let in: {}",
                    cfg.firewall.remote
                );
            }
            print_state(dir)?;
        }
        FirewallCmd::Remove => {
            let cfg = Config::load_or_init(dir)?;
            firewall::system().remove(&cfg.firewall.rule_name)?;
            println!("removed rule {:?} (group Daemun)", cfg.firewall.rule_name);
        }
    }
    Ok(())
}

pub fn run_gate(open: bool) -> anyhow::Result<()> {
    match ctl::call(Request::SetGate { open })? {
        Some(resp) => expect_ok(resp)?,
        None => bail!("server not running: the gate exists only while it runs"),
    }
    if open {
        println!("gate open: accepting new connections");
    } else {
        println!("gate closed: no new connections; running sessions continue");
    }
    Ok(())
}

fn set_port_offline(dir: &DataDir, port: u16, firewall: bool) -> anyhow::Result<()> {
    let mut cfg = Config::load_or_init(dir)?;
    if cfg.server.port == port {
        println!("port is already {port}");
        return Ok(());
    }
    // Catch a taken port now rather than at the next start.
    let addr = format!("{}:{port}", cfg.server.listen_addr);
    std::net::TcpListener::bind(&addr).with_context(|| format!("port {port} cannot be used"))?;
    println!("[1/2] {addr} is free");

    cfg.server.port = port;
    cfg.save(dir)?;
    println!("[2/2] saved {}", dir.config_file().display());
    if firewall && cfg.firewall.manage {
        sync_rule(&cfg, port)?;
    }
    println!("server not running: it will listen on {port} when started");
    Ok(())
}

fn sync_locally(dir: &DataDir, port: Option<u16>) -> anyhow::Result<()> {
    let cfg = Config::load_or_init(dir)?;
    if !cfg.firewall.manage {
        bail!("[firewall].manage is false in config.toml");
    }
    sync_rule(&cfg, port.unwrap_or(cfg.server.port))
}

fn sync_rule(cfg: &Config, port: u16) -> anyhow::Result<()> {
    let rule = FirewallRule::for_config(&cfg.firewall);
    let outcome = firewall::system().sync(&rule)?;
    let what = match outcome {
        SyncOutcome::Created => "created",
        SyncOutcome::Updated => "updated",
        SyncOutcome::Unchanged => "already in sync",
    };
    println!(
        "firewall rule {:?}: {what} (TCP, any port daemun.exe listens on; now {port}: {})",
        rule.name,
        rule.program.display()
    );
    Ok(())
}

fn print_state(dir: &DataDir) -> anyhow::Result<()> {
    let cfg = Config::load_or_init(dir)?;
    if !cfg.firewall.manage {
        return Ok(());
    }
    let rule = FirewallRule::for_config(&cfg.firewall);
    match firewall::system().state(&rule) {
        FirewallState::InSync { .. } => {}
        FirewallState::OverriddenByPolicy => {
            println!("warning: group policy ignores local firewall rules; this rule has no effect")
        }
        other => println!("state: {other:?}"),
    }
    Ok(())
}

fn server_status() -> anyhow::Result<Option<Status>> {
    match ctl::call(Request::Status)? {
        None => Ok(None),
        Some(Response::Status(s)) => Ok(Some(s)),
        Some(Response::Error(e)) => Err(e.into()),
        Some(other) => bail!("unexpected answer from the server: {other:?}"),
    }
}

fn expect_ok(resp: Response) -> anyhow::Result<()> {
    match resp {
        Response::Error(e) => Err(e.into()),
        _ => Ok(()),
    }
}
