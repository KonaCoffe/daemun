//! `daemun log ...`: the running server's live log and its log level (docs/DESIGN.md §21),
//! and the size and cleanup of the daily audit and server log files (§7.1).

use std::time::Duration;

use anyhow::bail;
use clap::Subcommand;
use daemun_core::api::{LogFilter, LogKind, LogLevelInfo, LogLine, LogUsage};
use daemun_core::config::{Config, DataDir, RetentionConfig};
use daemun_core::dur::Dur;
use daemun_core::ipc::{Request, Response};

use crate::ctl::{call_ok, human_bytes};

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
    /// How much room the audit log and the server log files take, and how long they are kept
    Usage,
    /// Remove daily files older than --keep-days now. `[retention]` in config.toml does
    /// this once a day by itself
    Prune {
        /// audit (who did what) or server (everything the server logged)
        #[arg(value_parser = ["audit", "server"])]
        kind: String,
        /// Days to keep, today included (1 keeps today only)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        keep_days: u32,
    },
    /// Show or change how long and how much is kept ([retention] in config.toml). A
    /// running server applies it at once and cleans up; 0 means no limit
    Retention {
        /// Days of audit log kept
        #[arg(long)]
        audit_days: Option<u32>,
        /// MB of audit log kept in all
        #[arg(long)]
        audit_max_mb: Option<u32>,
        /// Days of server log kept
        #[arg(long)]
        log_days: Option<u32>,
        /// MB of server log kept in all
        #[arg(long)]
        log_max_mb: Option<u32>,
        /// MB of one server log file before the next one starts
        #[arg(long)]
        log_file_max_mb: Option<u32>,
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

fn print_usage(name: &str, u: &LogUsage) {
    let mut keep = match u.keep_days {
        0 => "kept forever".to_string(),
        d => format!("kept {d} days"),
    };
    if u.max_mb > 0 {
        keep += &format!(", at most {} MB", u.max_mb);
    }
    println!(
        "{name:<7} {:>4} files {:>10}  oldest {:<10}  {keep}",
        u.files,
        human_bytes(u.bytes),
        u.oldest.as_deref().unwrap_or("-")
    );
}

fn print_retention(r: &RetentionConfig) {
    let v = |n: u32, unit: &str| match n {
        0 => "no limit".to_string(),
        n => format!("{n} {unit}"),
    };
    println!(
        "audit   keep {:<10} at most {}",
        v(r.audit_days, "days"),
        v(r.audit_max_mb, "MB")
    );
    println!(
        "server  keep {:<10} at most {}",
        v(r.log_days, "days"),
        v(r.log_max_mb, "MB")
    );
    println!("        one file up to {}", v(r.log_file_max_mb, "MB"));
}

pub fn run(dir: &DataDir, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Retention {
            audit_days,
            audit_max_mb,
            log_days,
            log_max_mb,
            log_file_max_mb,
        } => {
            let current = match call_ok(Request::Retention { set: None })? {
                Some(Response::Retention(r)) => Some(r),
                Some(other) => bail!("unexpected answer {other:?}"),
                None => None,
            };
            let mut r = match &current {
                Some(r) => r.clone(),
                None => Config::load(dir)?.retention,
            };
            let before = r.clone();
            for (field, value) in [
                (&mut r.audit_days, audit_days),
                (&mut r.audit_max_mb, audit_max_mb),
                (&mut r.log_days, log_days),
                (&mut r.log_max_mb, log_max_mb),
                (&mut r.log_file_max_mb, log_file_max_mb),
            ] {
                if let Some(v) = value {
                    *field = v;
                }
            }
            if r != before {
                if current.is_some() {
                    match call_ok(Request::Retention {
                        set: Some(r.clone()),
                    })? {
                        Some(Response::Retention(saved)) => r = saved,
                        Some(other) => bail!("unexpected answer {other:?}"),
                        None => bail!("the server stopped; run the command again"),
                    }
                } else {
                    if r.log_file_max_mb > 0 && r.log_max_mb > 0 && r.log_file_max_mb > r.log_max_mb
                    {
                        bail!("--log-file-max-mb must not be larger than --log-max-mb");
                    }
                    daemun_core::acl::secure_data_dir(dir.path())?;
                    let mut cfg = Config::load_or_init(dir)?;
                    cfg.retention = r.clone();
                    cfg.save(dir)?;
                    println!("saved; the server applies it when it starts");
                }
            }
            print_retention(&r);
        }
        Cmd::Usage => {
            let s = match call_ok(Request::LogStorage)? {
                Some(Response::LogStorage(s)) => s,
                Some(other) => bail!("unexpected answer {other:?}"),
                // Stopped: read the folders directly.
                None => {
                    let keep = Config::load(dir)?.retention;
                    daemun_core::api::LogStorage {
                        audit: daemun_server::retention::usage(
                            dir,
                            LogKind::Audit,
                            keep.audit_days,
                            keep.audit_max_mb,
                        )?,
                        server: daemun_server::retention::usage(
                            dir,
                            LogKind::Server,
                            keep.log_days,
                            keep.log_max_mb,
                        )?,
                    }
                }
            };
            print_usage("audit", &s.audit);
            print_usage("server", &s.server);
        }
        Cmd::Prune { kind, keep_days } => {
            let kind = if kind == "audit" {
                LogKind::Audit
            } else {
                LogKind::Server
            };
            let r = match call_ok(Request::LogPrune { kind, keep_days })? {
                Some(Response::LogPruned(r)) => r,
                Some(other) => bail!("unexpected answer {other:?}"),
                None => daemun_server::retention::prune(dir, kind, keep_days)?,
            };
            println!("removed {} files ({})", r.files, human_bytes(r.bytes));
        }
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
