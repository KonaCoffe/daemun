//! `daemun agent ...` (docs/DESIGN.md §18). Agents live in the running server: their tunnels
//! and tokens are its, so every command goes through it.

use std::path::PathBuf;

use anyhow::bail;
use clap::Subcommand;
use daemun_core::api::{AgentInfo, AgentToken};
use daemun_core::ipc::{Request, Response};
use daemun_core::update::{now_unix, stamp};

use crate::ctl::{call_ok, human_duration};

#[derive(Subcommand)]
pub enum Cmd {
    /// Register an agent and print the one-time token to enroll it with
    Add {
        name: String,
        /// Daemun's address as the agent reaches it (default: this computer's name)
        #[arg(long)]
        address: Option<String>,
    },
    /// List agents: online, version, exports
    List,
    /// Remove an agent; its tunnel is cut at once and its keys stop working
    Del { name: String },
    /// A new token for an agent (server replaced, keys lost)
    Rekey {
        name: String,
        #[arg(long)]
        address: Option<String>,
    },
    /// Send a new daemun-agent.exe to agents; each swaps it in and comes back with it, or
    /// rolls back
    Update {
        /// Agent name, or --all
        #[arg(required_unless_present = "all")]
        name: Option<String>,
        #[arg(long, conflicts_with = "name")]
        all: bool,
        /// The new daemun-agent.exe, a path on this server
        exe: PathBuf,
        #[arg(long)]
        sha256: Option<String>,
        #[arg(long)]
        allow_downgrade: bool,
    },
}

fn need(r: Option<Response>) -> anyhow::Result<Response> {
    r.ok_or_else(|| anyhow::anyhow!("no Daemun server is running; agents connect to it"))
}

fn print_token(t: &AgentToken) {
    println!(
        "agent '{}' registered; the token works once, until {}",
        t.name,
        stamp(t.expires_unix)
    );
    println!();
    println!("on the agent's server, as administrator:");
    println!("  {}", t.command);
    println!("  daemun-agent service install");
}

fn print_list(list: &[AgentInfo]) {
    if list.is_empty() {
        println!("no agents; add one with `daemun agent add <name>`");
        return;
    }
    let now = now_unix();
    println!(
        "{:<16} {:<10} {:<10} {:<22} EXPORTS",
        "NAME", "STATE", "VERSION", "LAST SEEN"
    );
    for a in list {
        let state = match (a.enrolled, a.online) {
            (false, _) => "pending",
            (true, true) => "online",
            (true, false) => "offline",
        };
        let seen = match (a.online, a.connected_unix, a.last_seen_unix) {
            (true, Some(t), _) => format!("up {}", human_duration(now.saturating_sub(t))),
            (_, _, Some(t)) => stamp(t),
            _ => "-".into(),
        };
        let exports: Vec<String> = a
            .exports
            .iter()
            .map(|e| format!("{}({})", e.name, e.perm))
            .collect();
        let shell = if a.shell { " +shell" } else { "" };
        println!(
            "{:<16} {:<10} {:<10} {:<22} {}{shell}",
            a.name,
            state,
            a.version.as_deref().unwrap_or("-"),
            seen,
            exports.join(" ")
        );
    }
}

pub fn run(cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Add { name, address } => match need(call_ok(Request::AgentAdd { name, address })?)? {
            Response::AgentToken(t) => print_token(&t),
            other => bail!("unexpected answer {other:?}"),
        },
        Cmd::Rekey { name, address } => {
            match need(call_ok(Request::AgentRekey { name, address })?)? {
                Response::AgentToken(t) => print_token(&t),
                other => bail!("unexpected answer {other:?}"),
            }
        }
        Cmd::List => match need(call_ok(Request::AgentList)?)? {
            Response::Agents(list) => print_list(&list),
            other => bail!("unexpected answer {other:?}"),
        },
        Cmd::Del { name } => {
            need(call_ok(Request::AgentDel { name: name.clone() })?)?;
            println!("removed agent '{name}'; its tunnel was cut");
        }
        Cmd::Update {
            name,
            all: _,
            exe,
            sha256,
            allow_downgrade,
        } => {
            let exe = std::path::absolute(&exe)?;
            let req = Request::AgentUpdate {
                names: name.into_iter().collect(),
                exe,
                sha256,
                allow_downgrade,
            };
            match need(call_ok(req)?)? {
                Response::AgentUpdate(results) => {
                    let mut failed = 0;
                    for r in &results {
                        let mark = if r.ok { "ok" } else { "FAILED" };
                        println!("{:<16} {mark:<7} {}", r.name, r.message);
                        failed += usize::from(!r.ok);
                    }
                    if failed > 0 {
                        bail!("{failed} of {} agents were not updated", results.len());
                    }
                }
                other => bail!("unexpected answer {other:?}"),
            }
        }
    }
    Ok(())
}
