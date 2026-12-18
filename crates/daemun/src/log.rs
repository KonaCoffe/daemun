//! `daemun log ...`: the running server's live log and its log level (docs/DESIGN.md §21).

use std::time::Duration;

use anyhow::bail;
use clap::Subcommand;
use daemun_core::api::{LogFilter, LogLevelInfo, LogLine};
use daemun_core::dur::Dur;
use daemun_core::ipc::{Request, Response};

use crate::ctl::call_ok;

#[derive(Subcommand)]
pub enum Cmd {
    /// Show recent log lines of the running server
    Tail {
        /// Keep showing new lines (Ctrl+C to stop)
        #[arg(short, long)]
        follow: bool,
        /// Lines to show first
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
        /// Lowest level shown: error, warn, info, debug, trace
        #[arg(long)]
        level: Option<String>,
        /// Only lines about this shared folder
        #[arg(long)]
        share: Option<String>,
        /// Only lines about this account
        #[arg(long)]
        user: Option<String>,
        /// Only lines containing this text
        #[arg(long)]
        grep: Option<String>,
    },
    /// Show the log level, or set it for a while: e.g. `remote=debug --for 30m`
    /// (short names: remote, ftp, sftp, ssh, web). `default` goes back
    Level {
        spec: Option<String>,
        /// How long before it goes back by itself (e.g. 30m, 2h)
        #[arg(long = "for", value_name = "DURATION")]
        for_: Option<Dur>,
    },
}

fn print(l: &LogLine) {
    let secs = l.time_ms / 1000;
    let fields: String = l.fields.iter().map(|(k, v)| format!(" {k}={v}")).collect();
    println!(
        "{:02}:{:02}:{:02}.{:03}Z {:<5} {}: {}{fields}",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60,
        l.time_ms % 1000,
        l.level,
        l.target,
        l.message
    );
}

fn print_level(i: &LogLevelInfo) {
    match i.until_unix {
        Some(until) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            println!(
                "level: {} (back to '{}' in {} min)",
                i.spec,
                i.base,
                until.saturating_sub(now).div_ceil(60)
            );
        }
        None if i.spec != i.base => println!("level: {} (starting level '{}')", i.spec, i.base),
        None => println!("level: {}", i.spec),
    }
}

fn not_running() -> anyhow::Error {
    anyhow::anyhow!(
        "the server is not running: the live log exists only while it runs (older lines are in the logs folder)"
    )
}

pub fn run(cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Level { spec, for_ } => {
            let req = Request::LogLevel {
                spec,
                minutes: for_.map(|d| Duration::from(d).as_secs().div_ceil(60)),
            };
            match call_ok(req)? {
                Some(Response::LogLevel(i)) => print_level(&i),
                Some(other) => bail!("unexpected answer {other:?}"),
                None => return Err(not_running()),
            }
        }
        Cmd::Tail {
            follow,
            lines,
            level,
            share,
            user,
            grep,
        } => {
            let filter = LogFilter {
                level,
                share,
                user,
                agent: None,
                text: grep,
            };
            let mut after = 0;
            let mut limit = lines.max(1);
            loop {
                let req = Request::LogSince {
                    after,
                    filter: filter.clone(),
                    limit,
                };
                let (got, last) = match call_ok(req)? {
                    Some(Response::Logs { lines, last }) => (lines, last),
                    Some(other) => bail!("unexpected answer {other:?}"),
                    None if after > 0 => bail!("the server stopped"),
                    None => return Err(not_running()),
                };
                for l in &got {
                    print(l);
                }
                after = last;
                if !follow {
                    return Ok(());
                }
                limit = daemun_server::livelog::RING;
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
    Ok(())
}
