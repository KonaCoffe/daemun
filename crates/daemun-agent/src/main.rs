use std::path::PathBuf;

use clap::{Parser, Subcommand};
use daemun_agent::enroll::{EnrollOptions, enroll};
use daemun_agent::service;
use daemun_agent::{Agent, AgentConfig, AgentDir, ExportDir, TunnelState};

#[derive(Parser)]
#[command(
    name = "daemun-agent",
    version,
    about = "Lets a Daemun server mount this server's folders and open its shell"
)]
struct Cli {
    /// Data folder (settings, keys, logs). Default: %ProgramData%\DaemunAgent on Windows,
    /// /var/lib/daemun-agent on Linux, /Library/Application Support/DaemunAgent on macOS
    #[arg(long, global = true, env = "DAEMUN_AGENT_DATA_DIR")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Register with Daemun using the token from `daemun agent add`
    Enroll {
        token: String,
        /// A folder to offer: name=path[:perm], perm of r, w, d, m (default r). Repeat it
        #[arg(long = "export", value_name = "NAME=PATH[:PERM]")]
        exports: Vec<String>,
        /// Allow shells and commands (they run as this service's account)
        #[arg(long)]
        shell: bool,
        /// Daemun's address from here (host:port), if not the one in the token
        #[arg(long)]
        server: Option<String>,
    },
    /// Run in the foreground (Ctrl+C to stop)
    Run,
    /// Settings and whether the tunnel is up
    Status,
    /// The Windows service (install, uninstall, start, stop, status)
    Service {
        #[command(subcommand)]
        cmd: service::Cmd,
    },
}

fn main() {
    if let Err(e) = real_main() {
        eprintln!("Error: {e:#}");
        std::process::exit(1);
    }
}

fn parse_server(s: &str) -> anyhow::Result<(String, u16)> {
    let (host, port) = s
        .rsplit_once(':')
        .ok_or_else(|| anyhow::anyhow!("--server takes host:port"))?;
    Ok((host.trim_matches(['[', ']']).to_string(), port.parse()?))
}

fn real_main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let dir = cli
        .data_dir
        .map(AgentDir::new)
        .unwrap_or_else(AgentDir::system_default);
    let filter = tracing_subscriber::EnvFilter::try_from_env("DAEMUN_LOG")
        .unwrap_or_else(|_| "info,russh=warn".into());
    let log_file = match &cli.command {
        // Under the service manager there is no console: logs\agent.log instead.
        Command::Service { cmd } if service::logs_to_file(cmd) => {
            std::fs::create_dir_all(dir.log_dir())?;
            Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir.log_dir().join("agent.log"))?,
            )
        }
        _ => None,
    };
    match log_file {
        Some(f) => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            .init(),
        None => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(daemun_core::term::colors(daemun_core::term::Stream::Stderr))
            .with_writer(std::io::stderr)
            .init(),
    }
    if let Command::Service { cmd } = cli.command {
        return service::run(&dir, cmd);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    match cli.command {
        Command::Enroll {
            token,
            exports,
            shell,
            server,
        } => {
            let exports = exports
                .iter()
                .map(|e| ExportDir::parse(e))
                .collect::<anyhow::Result<Vec<_>>>()?;
            let server = server.as_deref().map(parse_server).transpose()?;
            let cfg = rt.block_on(enroll(
                &dir,
                EnrollOptions {
                    token,
                    exports,
                    shell,
                    server,
                },
            ))?;
            println!(
                "enrolled as '{}' with {}:{}; settings in {}",
                cfg.name,
                cfg.server,
                cfg.port,
                dir.config_file().display()
            );
            println!(
                "next, as administrator: daemun-agent service install (or daemun-agent run to try it in this console)"
            );
            Ok(())
        }
        Command::Run => {
            daemun_core::acl::secure_data_dir(dir.path())?;
            let agent = Agent::load(dir)?;
            rt.block_on(agent.run(daemun_server::shutdown_signal()));
            Ok(())
        }
        Command::Status => {
            let cfg = AgentConfig::load(&dir)?;
            println!("name:    {}", cfg.name);
            println!("daemun:  {}:{} ({})", cfg.server, cfg.port, cfg.server_key);
            println!("shell:   {}", if cfg.shell { "allowed" } else { "off" });
            for e in &cfg.exports {
                println!("export:  {} = {} ({})", e.name, e.path.display(), e.perm);
            }
            match std::fs::read(dir.tunnel_file())
                .ok()
                .and_then(|b| serde_json::from_slice::<TunnelState>(&b).ok())
            {
                Some(t) => println!(
                    "tunnel:  last up at {} (version {}, pid {})",
                    daemun_core::update::stamp(t.since_unix),
                    t.version,
                    t.pid
                ),
                None => println!("tunnel:  never up"),
            }
            Ok(())
        }
        Command::Service { .. } => unreachable!("handled above"),
    }
}
