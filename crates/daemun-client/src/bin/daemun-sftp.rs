//! `daemun-sftp`: an SFTP client in one file (docs/DESIGN.md §27).

use std::fs::File;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::path::PathBuf;

use clap::Parser;
use daemun_client::cli::{self, ConnectArgs};
use daemun_client::sftp::{Command, Sftp};
use daemun_client::term::Modes;
use daemun_client::{Error, Target, connect};

/// Copies and manages files on an SFTP server. Type help at the prompt for its commands.
/// With -b, or when stdin is not a terminal, commands are read line by line and the first
/// that fails ends the program with exit code 1. Any other failure, such as a refused login,
/// exits with 255.
#[derive(Parser)]
#[command(name = "daemun-sftp", version)]
struct Cli {
    #[command(flatten)]
    connect: ConnectArgs,
    /// Read commands from this file, one a line. - is stdin
    #[arg(short, long, value_name = "FILE")]
    batch: Option<PathBuf>,
    /// Without a user: the account running this program. PATH is the folder to start in
    #[arg(value_name = "[USER@]HOST[:PATH]")]
    target: String,
}

fn main() {
    cli::main("daemun-sftp", run(Cli::parse()));
}

async fn run(cli: Cli) -> Result<u32, Error> {
    let interactive = cli.batch.is_none() && std::io::stdin().is_terminal();
    let batch = match cli.batch.filter(|b| b.as_os_str() != "-") {
        Some(path) => Some(File::open(&path).map_err(|e| Error::File {
            path: path.display().to_string(),
            why: e.to_string(),
        })?),
        None => None,
    };
    let _modes = Modes::display();
    let (target, folder) = Target::split_path(&cli.target);
    let session = connect(&cli.connect.options(target)?).await?;
    let local_dir = std::env::current_dir()?;
    let progress = std::io::stdout().is_terminal();
    let mut sftp = Sftp::new(session.sftp().await?, local_dir, progress).await?;
    if let Some(folder) = folder.filter(|f| !f.is_empty()) {
        sftp.run(Command::Cd(folder.into())).await?;
    }
    let end = match batch {
        Some(file) => follow(&mut sftp, BufReader::new(file), false).await,
        None => follow(&mut sftp, std::io::stdin().lock(), interactive).await,
    };
    session.close().await;
    end
}

/// Runs the commands in `input` until it ends or one says exit.
async fn follow(sftp: &mut Sftp, mut input: impl BufRead, interactive: bool) -> Result<u32, Error> {
    for number in 1.. {
        if interactive {
            print!("sftp> ");
            std::io::stdout().flush()?;
        }
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            if interactive {
                println!();
            }
            break;
        }
        let done = match Command::parse(&line) {
            Ok(None) => continue,
            Ok(Some(Command::Exit)) => break,
            Ok(Some(command)) => sftp.run(command).await,
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            if !interactive {
                eprint!("daemun-sftp: line {number}: ");
            }
            eprintln!("{e}");
            if !sftp.is_alive().await {
                return Err(Error::Lost);
            }
            if !interactive {
                return Ok(1);
            }
        }
    }
    Ok(0)
}
