//! What `daemun-ssh` and `daemun-sftp` share (docs/DESIGN.md §27): [`connect`] reaches the
//! server, checks its host key and logs in; [`Session`] then runs a program or SFTP on it.

mod auth;
pub mod cli;
mod hostkey;
mod session;
pub mod sftp;
mod target;
pub mod term;

use std::path::PathBuf;

pub use hostkey::HostKeyPolicy;
pub use session::{Io, Pty, Session, connect};
pub use target::Target;

pub struct Options {
    pub target: Target,
    /// `~/.ssh`: `known_hosts` and the default keys.
    pub ssh_dir: PathBuf,
    pub host_keys: HostKeyPolicy,
    /// Private keys to log in with. Empty: `id_ed25519` and `id_rsa` of `ssh_dir`, if there.
    pub keys: Vec<PathBuf>,
    pub password: Password,
}

pub enum Password {
    /// Ask on the terminal when the server wants one.
    Ask,
    /// From `--password-stdin`. Tried once.
    Given(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Target(String),
    #[error("cannot connect to {to}: {why}")]
    Connect { to: String, why: String },
    #[error("the host key of {host} is not trusted yet ({fingerprint})")]
    HostKeyUnknown { host: String, fingerprint: String },
    #[error(
        "THE HOST KEY OF {host} HAS CHANGED: {fingerprint} is not the key in {file}. \
         Someone may be posing as the server. If its key was really replaced, delete its line from that file"
    )]
    HostKeyChanged {
        host: String,
        fingerprint: String,
        file: String,
    },
    #[error("cannot read {file}: {why}")]
    KnownHosts { file: String, why: String },
    #[error("login failed for {who}: {why}")]
    Login { who: String, why: String },
    #[error("the server refused {0}")]
    Refused(&'static str),
    #[error("the connection closed before the remote program reported its exit code")]
    Closed,
    #[error("the remote program was ended by signal {0}")]
    Killed(String),
    /// A line that `daemun-sftp` cannot read as a command.
    #[error("{0}")]
    Command(String),
    /// A file or folder, here or on the server.
    #[error("{path}: {why}")]
    File { path: String, why: String },
    #[error("the copy is not whole: {0} left out")]
    LeftOut(usize),
    #[error("the connection to the server was lost")]
    Lost,
    #[error("{}", explain(.0))]
    Ssh(#[from] russh::Error),
    #[error("SFTP: {0}")]
    Sftp(#[from] russh_sftp::client::error::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn explain(e: &russh::Error) -> String {
    match e {
        russh::Error::NoCommonAlgo { kind, theirs, .. } => format!(
            "this client shares no {} algorithm with the server, which has {}",
            format!("{kind:?}").to_lowercase(),
            printable(&theirs.join(", "))
        ),
        e => format!("the connection failed: {e}"),
    }
}

/// One line of server-sent text for the screen. Control characters could move the cursor and
/// draw a fake prompt over the real one, so they become `?`.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() && c != '\t' { '?' } else { c })
        .collect()
}
