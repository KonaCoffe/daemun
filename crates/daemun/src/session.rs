//! `daemun session ...`.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::bail;
use clap::Subcommand;
use daemun_core::ipc::{Request, Response};

use crate::ctl::{call_ok, human_bytes, human_duration};

#[derive(Subcommand)]
pub enum Cmd {
    /// Show who is connected
    List,
    /// Disconnect a session by its ID
    Kick { id: u64 },
}

pub fn run(cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::List => {
            let Some(Response::Sessions(list)) = call_ok(Request::SessionList)? else {
                bail!("no Daemun server is running");
            };
            if list.is_empty() {
                println!("no one is connected");
                return Ok(());
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            println!(
                "{:>4}  {:<20} {:<22} {:>8} {:>10} {:>10}",
                "ID", "USER", "FROM", "FOR", "SENT", "RECEIVED"
            );
            for s in list {
                println!(
                    "{:>4}  {:<20} {:<22} {:>8} {:>10} {:>10}",
                    s.id,
                    s.user,
                    s.peer,
                    human_duration(now.saturating_sub(s.started_unix)),
                    human_bytes(s.bytes_sent),
                    human_bytes(s.bytes_received)
                );
            }
        }
        Cmd::Kick { id } => {
            if call_ok(Request::SessionKick { id })?.is_none() {
                bail!("no Daemun server is running");
            }
            println!("disconnected session {id}");
        }
    }
    Ok(())
}
