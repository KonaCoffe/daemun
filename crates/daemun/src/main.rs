mod admin;
mod agent;
mod ctl;
mod installer;
mod log;
mod logging;
#[cfg(test)]
mod packaging_tests;
mod port;
mod run;
mod service;
mod session;
mod share;
#[cfg_attr(not(windows), allow(dead_code))]
mod update;
mod user;
mod web;

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use daemun_core::api::RunMode;
use daemun_core::config::DataDir;

#[derive(Parser)]
#[command(
    name = "daemun",
    version,
    about = "Lightweight self-hosted SSH/SFTP server"
)]
struct Cli {
    /// Data directory (config, accounts, host keys). Default: %ProgramData%\Daemun on
    /// Windows, /var/lib/daemun on Linux, /Library/Application Support/Daemun on macOS
    #[arg(long, global = true, env = "DAEMUN_DATA_DIR")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server in the foreground (Ctrl+C to stop)
    Run {
        /// Override the configured port for this run
        #[arg(long)]
        port: Option<u16>,
    },
    /// Install and control the Windows service
    #[command(subcommand)]
    Service(service::Cmd),
    /// Port, sessions and gate of the running server
    Status,
    /// Manage SFTP accounts
    #[command(subcommand)]
    User(user::UserCmd),
    /// Shared folders that accounts can mount
    #[command(subcommand)]
    Share(share::ShareCmd),
    /// Space limits
    #[command(subcommand)]
    Quota(share::QuotaCmd),
    /// The running server's live log and log level; size and cleanup of the log files
    #[command(subcommand)]
    Log(log::Cmd),
    /// List or disconnect live sessions
    #[command(subcommand)]
    Session(session::Cmd),
    /// Show or change the SFTP port while running
    #[command(subcommand)]
    Port(port::PortCmd),
    /// Keep the Windows Firewall rule in step with the port
    #[command(subcommand)]
    Firewall(port::FirewallCmd),
    /// Close or open the gate: stop or resume accepting new connections
    Gate {
        #[arg(value_parser = ["open", "close"])]
        state: String,
    },
    /// Web console administrators
    #[command(subcommand)]
    Admin(admin::Cmd),
    /// Web console features
    #[command(subcommand)]
    Web(web::Cmd),
    /// Show the host key fingerprint
    Hostkey,
    /// Agents on other servers: enroll, list, remove, update
    #[command(subcommand)]
    Agent(agent::Cmd),
    /// Writes config.toml for the Windows installer (docs/DESIGN.md §14.3)
    #[command(hide = true)]
    InstallConfig {
        /// `key=value`: port, web, cert, key, remote, update
        values: Vec<String>,
    },
}

fn main() {
    let res = real_main();
    if let Err(e) = &res {
        eprintln!("Error: {e:#}");
    }
    pause_if_own_window();
    std::process::exit(if res.is_ok() { 0 } else { 1 });
}

/// After a UAC prompt (or a double-click) Windows gives daemun a console window of its own,
/// which would close before the output can be read. Wait for Enter in that case only.
fn pause_if_own_window() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::GetConsoleProcessList;
        let mut ids = [0u32; 2];
        // SAFETY: the buffer holds two process ids; the call writes at most that many.
        let attached = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
        // An installer or a script that started us with pipes is not a person at a window.
        if attached == 1 && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            eprintln!();
            eprint!("Press Enter to close this window.");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }
}

fn real_main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let dir = cli
        .data_dir
        .map(DataDir::new)
        .unwrap_or_else(DataDir::system_default);
    ctl::set_data_dir(dir.path());
    // Before anything is written there: these may create the folder, keys, accounts or
    // settings, and `ProgramData` would let every local user read them. The service locks
    // it in `service install` and `service run`; the rest only talk to the pipe.
    if matches!(
        cli.command,
        Command::Run { .. }
            | Command::User(_)
            | Command::Share(_)
            | Command::Port(_)
            | Command::Firewall(_)
            | Command::Admin(_)
            | Command::Web(_)
            | Command::Hostkey
            | Command::InstallConfig { .. }
    ) {
        daemun_core::acl::secure_data_dir(dir.path())?;
    }
    match &cli.command {
        Command::Run { .. } => logging::init(&dir, logging::Mode::Foreground),
        // Starts once the service manager has connected.
        Command::Service(service::Cmd::Run) => {}
        _ => logging::init(&dir, logging::Mode::Console),
    }

    match cli.command {
        Command::Run { port } => run::run_blocking(
            dir,
            run::RunOptions {
                port,
                run_mode: RunMode::Foreground,
            },
            || {},
            daemun_server::shutdown_signal(),
        ),
        Command::Service(cmd) => service::run(&dir, cmd),
        Command::Status => ctl::status(),
        Command::User(cmd) => user::run(&dir, cmd),
        Command::Share(cmd) => share::run(&dir, cmd),
        Command::Quota(cmd) => share::run_quota(cmd),
        Command::Session(cmd) => session::run(cmd),
        Command::Log(cmd) => log::run(&dir, cmd),
        Command::Port(cmd) => port::run_port(&dir, cmd),
        Command::Firewall(cmd) => port::run_firewall(&dir, cmd),
        Command::Gate { state } => port::run_gate(state == "open"),
        Command::Admin(cmd) => admin::run(&dir, cmd),
        Command::Web(cmd) => web::run(&dir, cmd),
        Command::Agent(cmd) => agent::run(cmd),
        Command::InstallConfig { values } => installer::run(&dir, &values),
        Command::Hostkey => {
            let key = daemun_server::load_or_create_host_key(&dir.host_key_file())?;
            println!("{}", daemun_server::fingerprint(&key));
            Ok(())
        }
    }
}
