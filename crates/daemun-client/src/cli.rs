//! Command-line options both programs take.

use std::io::BufRead;
use std::path::PathBuf;

use crate::{Error, HostKeyPolicy, Options, Password, Target};

#[derive(clap::Args)]
pub struct ConnectArgs {
    /// Port of the SSH server (a Daemun server listens on 2222 unless told otherwise)
    #[arg(short, long, visible_short_alias = 'P', default_value_t = 22)]
    port: u16,
    /// Private key to log in with. Repeat it for several. Default: id_ed25519 and id_rsa in
    /// ~/.ssh, if they exist
    #[arg(short, long = "identity", value_name = "FILE")]
    identities: Vec<PathBuf>,
    /// Read the password from the first line of stdin instead of prompting
    #[arg(long)]
    password_stdin: bool,
    /// What to do with a server that ~/.ssh/known_hosts does not name. One whose key has
    /// changed is always refused
    #[arg(long, value_enum, value_name = "POLICY", default_value_t = HostKeyPolicy::Ask)]
    host_key: HostKeyPolicy,
}

impl ConnectArgs {
    /// `spec` is `[user@]host`.
    pub fn options(self, spec: &str) -> Result<Options, Error> {
        let target = Target::parse(spec, self.port)?;
        let home = std::env::home_dir()
            .ok_or_else(|| std::io::Error::other("this account has no home folder"))?;
        let password = if self.password_stdin {
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            Password::Given(line.trim_end_matches(['\r', '\n']).to_string())
        } else {
            Password::Ask
        };
        Ok(Options {
            target,
            ssh_dir: home.join(".ssh"),
            host_keys: self.host_key,
            keys: self.identities,
            password,
        })
    }
}

/// Runs a program's body, then ends the process with the exit code it returns, or with 255
/// after an error, as `ssh` does.
pub fn main(name: &str, body: impl Future<Output = Result<u32, Error>>) -> ! {
    let result = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(Error::from)
        .and_then(|rt| rt.block_on(body));
    std::process::exit(match result {
        Ok(code) => code as i32,
        Err(e) => {
            eprintln!("{name}: {e}");
            255
        }
    })
}
