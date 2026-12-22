//! `daemun-ssh`: an SSH client in one file (docs/DESIGN.md §27).

use std::io::IsTerminal;

use clap::Parser;
use daemun_client::cli::{self, ConnectArgs};
use daemun_client::term::{self, Modes, Size};
use daemun_client::{Error, Io, Pty, connect};
use tokio::sync::mpsc;

/// Opens a shell on an SSH server, or runs one command there. Exits with the remote exit
/// code, or 255 if the connection or the login fails.
#[derive(Parser)]
#[command(name = "daemun-ssh", version)]
struct Cli {
    #[command(flatten)]
    connect: ConnectArgs,
    /// Give the remote program a terminal, even for a command or without one here
    #[arg(short = 't', conflicts_with = "no_pty")]
    pty: bool,
    /// Never give the remote program a terminal
    #[arg(short = 'T')]
    no_pty: bool,
    /// Without a user: the account running this program
    #[arg(value_name = "[USER@]HOST")]
    target: String,
    /// Command to run instead of a shell
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<String>,
}

fn main() {
    cli::main("daemun-ssh", run(Cli::parse()));
}

async fn run(cli: Cli) -> Result<u32, Error> {
    let session = connect(&cli.connect.options(&cli.target)?).await?;
    let command = (!cli.command.is_empty()).then(|| cli.command.join(" "));
    let keyboard = std::io::stdin().is_terminal();
    let pty = (cli.pty || (command.is_none() && keyboard && !cli.no_pty)).then(|| Pty {
        term: std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".into()),
        size: term::size().unwrap_or(Size { cols: 80, rows: 24 }),
    });
    let sizes = match &pty {
        Some(pty) => term::sizes(pty.size)?,
        None => mpsc::channel(1).1,
    };
    let (mut out, mut err) = term::outputs()?;
    let modes = if pty.is_some() && keyboard {
        Modes::raw()?
    } else {
        Modes::display()
    };
    let io = Io {
        input: term::input(),
        sizes,
        out: &mut out,
        err: &mut err,
    };
    let end = session.run(command.as_deref(), pty.as_ref(), io).await;
    drop(modes);
    session.close().await;
    end
}
