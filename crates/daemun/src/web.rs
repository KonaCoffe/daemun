//! `daemun web ...`: what the web console offers (docs/DESIGN.md §24).

use anyhow::bail;
use clap::{Subcommand, ValueEnum};
use daemun_core::config::{Config, DataDir};
use daemun_core::ipc::{Request, Response};

use crate::ctl::call_ok;

#[derive(Subcommand)]
pub enum Cmd {
    /// Show whether the web terminal is on, or turn it on or off. It is a shell as the
    /// service account in the browser, for administrators with the terminal right only
    Terminal { state: Option<OnOff> },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

pub fn run(dir: &DataDir, cmd: Cmd) -> anyhow::Result<()> {
    let Cmd::Terminal { state } = cmd;
    let set = state.map(|s| s == OnOff::On);
    let on = match call_ok(Request::WebTerminal { set })? {
        Some(Response::WebTerminal(on)) => on,
        Some(other) => bail!("unexpected answer {other:?}"),
        None => {
            let mut cfg = Config::load_or_init(dir)?;
            if let Some(on) = set {
                cfg.web.terminal = on;
                cfg.save(dir)?;
            }
            cfg.web.terminal
        }
    };
    println!("web terminal: {}", if on { "on" } else { "off" });
    if set == Some(true) {
        println!("give an administrator the right with `daemun admin set <name> --terminal true`");
    }
    Ok(())
}
