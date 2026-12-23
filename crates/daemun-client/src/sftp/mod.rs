//! What `daemun-sftp` does with a connection (docs/DESIGN.md §27).

mod command;
mod transfer;

use std::io::Write;
use std::path::{Path, PathBuf};

use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as Failure;
use russh_sftp::protocol::{FileAttributes, FileType};

pub use command::Command;

use crate::{Error, printable};

/// The commands of `daemun-sftp`, with a current folder on each side.
pub struct Sftp {
    sftp: SftpSession,
    /// Current folder on the server, as the server spells it.
    cwd: String,
    /// Current folder on this computer. Kept here rather than in the process, whose own
    /// folder all of its threads share.
    local_dir: PathBuf,
    /// Show how far a transfer has come.
    progress: bool,
}

impl Sftp {
    pub async fn new(sftp: SftpSession, local_dir: PathBuf, progress: bool) -> Result<Self, Error> {
        let cwd = sftp.canonicalize(".").await?;
        Ok(Self {
            sftp,
            cwd,
            local_dir,
            progress,
        })
    }

    pub async fn run(&mut self, command: Command) -> Result<(), Error> {
        match command {
            Command::Ls(path) => self.ls(path.as_deref()).await,
            Command::Cd(path) => {
                let path = self.remote(&path);
                let at = remote_error(&path);
                let real = self.sftp.canonicalize(&path).await.map_err(&at)?;
                let attrs = self.sftp.metadata(&real).await.map_err(&at)?;
                if !attrs.file_type().is_dir() {
                    return Err(file_error(&path, "not a folder"));
                }
                self.cwd = real;
                Ok(())
            }
            Command::Pwd => show(&format!("{}\n", printable(&self.cwd))),
            Command::Get {
                recursive,
                remote,
                local,
            } => self.get(recursive, &remote, local.as_deref()).await,
            Command::Put {
                recursive,
                local,
                remote,
            } => self.put(recursive, &local, remote.as_deref()).await,
            Command::Mkdir(path) => {
                let path = self.remote(&path);
                let done = self.sftp.create_dir(&path).await;
                done.map_err(remote_error(&path))
            }
            Command::Rmdir(path) => {
                let path = self.remote(&path);
                let done = self.sftp.remove_dir(&path).await;
                done.map_err(remote_error(&path))
            }
            Command::Rm(path) => {
                let path = self.remote(&path);
                let done = self.sftp.remove_file(&path).await;
                done.map_err(remote_error(&path))
            }
            Command::Rename { from, to } => {
                let (from, to) = (self.remote(&from), self.remote(&to));
                let done = self.sftp.rename(&from, &to).await;
                done.map_err(remote_error(&format!("{from} to {to}")))
            }
            Command::Lcd(path) => {
                let path = self.local(&path);
                // Windows spells a canonical path \\?\C:\..., so there it only becomes absolute.
                let real = if cfg!(windows) {
                    std::path::absolute(&path)
                } else {
                    path.canonicalize()
                };
                let real = real.map_err(local_error(&path))?;
                if !std::fs::metadata(&real)
                    .map_err(local_error(&path))?
                    .is_dir()
                {
                    return Err(file_error(&path.display().to_string(), "not a folder"));
                }
                self.local_dir = real;
                Ok(())
            }
            Command::Lpwd => show(&format!("{}\n", self.local_dir.display())),
            Command::Lls(path) => self.lls(path.as_deref()),
            Command::Help => show(command::HELP),
            Command::Exit => Ok(()),
        }
    }

    /// Whether the server still answers. A refusal is an answer too.
    pub async fn is_alive(&self) -> bool {
        matches!(
            self.sftp.canonicalize(".").await,
            Ok(_) | Err(Failure::Status(_))
        )
    }

    async fn ls(&self, path: Option<&str>) -> Result<(), Error> {
        let path = path.map_or(self.cwd.clone(), |p| self.remote(p));
        let at = remote_error(&path);
        let attrs = self.sftp.metadata(&path).await.map_err(&at)?;
        let entries = if attrs.file_type().is_dir() {
            let entries = self.sftp.read_dir(&path).await.map_err(&at)?;
            entries.map(|e| (e.file_name(), e.metadata())).collect()
        } else {
            vec![(path, attrs)]
        };
        list(entries.into_iter().map(|(name, attrs)| {
            let size = attrs.size.unwrap_or_default();
            (name, attrs.file_type(), size)
        }))
    }

    fn lls(&self, path: Option<&str>) -> Result<(), Error> {
        let path = path.map_or(self.local_dir.clone(), |p| self.local(p));
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&path).map_err(local_error(&path))? {
            let entry = entry.map_err(local_error(&path))?;
            let attrs = entry.metadata().map_err(local_error(&entry.path()))?;
            let kind = if attrs.is_symlink() {
                FileType::Symlink
            } else if attrs.is_dir() {
                FileType::Dir
            } else {
                FileType::File
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            entries.push((name, kind, attrs.len()));
        }
        list(entries)
    }

    /// `path` as typed, on the server.
    fn remote(&self, path: &str) -> String {
        if path.starts_with('/') {
            path.to_string()
        } else {
            join(&self.cwd, path)
        }
    }

    /// `path` as typed, on this computer.
    fn local(&self, path: &str) -> PathBuf {
        self.local_dir.join(path)
    }

    async fn remote_is_dir(&self, path: &str) -> bool {
        let is_dir = |attrs: FileAttributes| attrs.file_type().is_dir();
        self.sftp.metadata(path).await.is_ok_and(is_dir)
    }
}

/// A path on the server, which separates with `/` whatever system it runs.
fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// One line for each entry, by name: its size, or what it is instead of a file.
fn list(entries: impl IntoIterator<Item = (String, FileType, u64)>) -> Result<(), Error> {
    let mut entries: Vec<_> = entries.into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut text = String::new();
    for (name, kind, size) in entries {
        let size = match kind {
            FileType::Dir => "<DIR>".to_string(),
            FileType::Symlink => "<LINK>".to_string(),
            FileType::File | FileType::Other => size.to_string(),
        };
        text.push_str(&format!("{size:>14}  {}\n", printable(&name)));
    }
    show(&text)
}

fn show(text: &str) -> Result<(), Error> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(())
}

fn file_error(path: &str, why: impl std::fmt::Display) -> Error {
    Error::File {
        path: printable(path),
        why: printable(&why.to_string()),
    }
}

fn local_error(path: &Path) -> impl Fn(std::io::Error) -> Error + use<> {
    let path = path.display().to_string();
    move |e| file_error(&path, e)
}

fn remote_error(path: &str) -> impl Fn(Failure) -> Error + use<> {
    let path = path.to_string();
    move |e| file_error(&path, reason(e))
}

fn reason(e: Failure) -> String {
    match e {
        Failure::Status(s) if s.error_message.is_empty() => s.status_code.to_string(),
        Failure::Status(s) => s.error_message,
        Failure::Timeout => "the server did not answer in time".into(),
        e => e.to_string(),
    }
}
