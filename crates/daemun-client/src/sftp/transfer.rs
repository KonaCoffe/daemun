//! `get` and `put`: files and whole folders, streamed.

use std::path::Path;
use std::time::{Duration, Instant};

use russh_sftp::protocol::FileType;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{Sftp, file_error, join, local_error, reason, remote_error, show};
use crate::{Error, printable, term};

const CHUNK: usize = 256 * 1024;

impl Sftp {
    pub(super) async fn get(
        &self,
        recursive: bool,
        remote: &str,
        local: Option<&str>,
    ) -> Result<(), Error> {
        let from = self.remote(remote);
        let attrs = self.sftp.metadata(&from).await;
        let attrs = attrs.map_err(remote_error(&from))?;
        let is_dir = attrs.file_type().is_dir();
        if is_dir && !recursive {
            return Err(file_error(&from, "a folder. get -r downloads it whole"));
        }

        let to = local.map_or(self.local_dir.clone(), |l| self.local(l));
        let to = match last_name(&from) {
            Some(name) if to.is_dir() => {
                check_name(name, cfg!(windows)).map_err(|why| {
                    file_error(&from, format!("{why}. Give the local name after it"))
                })?;
                to.join(name)
            }
            _ => to,
        };
        if !is_dir {
            return self.get_file(&from, &to, attrs.size).await;
        }

        let mut left_out = LeftOut::default();
        let mut folders = vec![(from, to)];
        while let Some((from, to)) = folders.pop() {
            if !to.is_dir() {
                std::fs::create_dir(&to).map_err(local_error(&to))?;
            }
            let entries = self.sftp.read_dir(&from).await;
            for entry in entries.map_err(remote_error(&from))? {
                let name = entry.file_name();
                let from = join(&from, &name);
                // The server chose this name: nothing touches the disk before this check.
                if let Err(why) = check_name(&name, cfg!(windows)) {
                    left_out.add(&from, why);
                    continue;
                }
                let to = to.join(&name);
                let mut attrs = entry.metadata();
                let listed = attrs.file_type();
                if !listed.is_dir() && !listed.is_file() {
                    // A link, or a server that does not say what it listed.
                    match self.sftp.metadata(&from).await {
                        Ok(target) => attrs = target,
                        Err(e) => {
                            left_out.add(&from, &reason(e));
                            continue;
                        }
                    }
                }
                match attrs.file_type() {
                    // It may lead back up and never end.
                    FileType::Dir if listed.is_symlink() => {
                        left_out.add(&from, "a link to a folder")
                    }
                    FileType::Dir => folders.push((from, to)),
                    FileType::Other if attrs.permissions.is_some() => {
                        left_out.add(&from, "not a regular file")
                    }
                    _ => self.get_file(&from, &to, attrs.size).await?,
                }
            }
        }
        left_out.end()
    }

    pub(super) async fn put(
        &self,
        recursive: bool,
        local: &str,
        remote: Option<&str>,
    ) -> Result<(), Error> {
        let from = self.local(local);
        let attrs = std::fs::metadata(&from).map_err(local_error(&from))?;
        if attrs.is_dir() && !recursive {
            let from = from.display().to_string();
            return Err(file_error(&from, "a folder. put -r uploads it whole"));
        }

        let to = remote.map_or(self.cwd.clone(), |r| self.remote(r));
        // Of the path as typed: `put -r .` uploads what is in the folder, not the folder.
        let to = match Path::new(local).file_name() {
            Some(name) if self.remote_is_dir(&to).await => {
                let name = name.to_str().ok_or_else(|| not_utf8(&from))?;
                join(&to, name)
            }
            _ => to,
        };
        if !attrs.is_dir() {
            return self.put_file(&from, &to).await;
        }

        let mut left_out = LeftOut::default();
        let mut folders = vec![(from, to)];
        while let Some((from, to)) = folders.pop() {
            if !self.remote_is_dir(&to).await {
                let made = self.sftp.create_dir(&to).await;
                made.map_err(remote_error(&to))?;
            }
            for entry in std::fs::read_dir(&from).map_err(local_error(&from))? {
                let entry = entry.map_err(local_error(&from))?;
                let from = entry.path();
                let name = entry.file_name();
                let to = join(&to, name.to_str().ok_or_else(|| not_utf8(&from))?);
                let shown = from.display().to_string();
                let is_link = entry.file_type().map_err(local_error(&from))?.is_symlink();
                let attrs = match std::fs::metadata(&from) {
                    Ok(attrs) => attrs,
                    Err(_) if is_link => {
                        left_out.add(&shown, "a link that leads nowhere");
                        continue;
                    }
                    Err(e) => return Err(local_error(&from)(e)),
                };
                if attrs.is_file() {
                    self.put_file(&from, &to).await?;
                } else if attrs.is_dir() && !is_link {
                    folders.push((from, to));
                } else if attrs.is_dir() {
                    left_out.add(&shown, "a link to a folder");
                } else {
                    left_out.add(&shown, "not a regular file");
                }
            }
        }
        left_out.end()
    }

    async fn get_file(&self, from: &str, to: &Path, size: Option<u64>) -> Result<(), Error> {
        let mut source = self.sftp.open(from).await.map_err(remote_error(from))?;
        let mut target = File::create(to).await.map_err(local_error(to))?;
        let mut meter = self.progress.then(|| Meter::new(from, size));
        let to = to.display().to_string();
        copy(&mut source, from, &mut target, &to, &mut meter).await
    }

    async fn put_file(&self, from: &Path, to: &str) -> Result<(), Error> {
        let mut source = File::open(from).await.map_err(local_error(from))?;
        let size = source.metadata().await.map_err(local_error(from))?.len();
        let mut target = self.sftp.create(to).await.map_err(remote_error(to))?;
        let mut meter = self.progress.then(|| Meter::new(to, Some(size)));
        let from = from.display().to_string();
        copy(&mut source, &from, &mut target, to, &mut meter).await
    }
}

/// Copies to the end and closes the target, whose last errors only show then.
async fn copy(
    source: &mut (impl AsyncRead + Unpin),
    from: &str,
    target: &mut (impl AsyncWrite + Unpin),
    to: &str,
    meter: &mut Option<Meter>,
) -> Result<(), Error> {
    let mut buf = vec![0; CHUNK];
    loop {
        let read = source.read(&mut buf).await;
        let n = read.map_err(|e| file_error(from, e))?;
        if n == 0 {
            break;
        }
        let written = target.write_all(&buf[..n]).await;
        written.map_err(|e| file_error(to, e))?;
        if let Some(meter) = meter {
            meter.add(n as u64);
        }
    }
    let closed = target.shutdown().await;
    closed.map_err(|e| file_error(to, e))
}

/// Whether `name`, one entry of a folder on the server, may become a file here. A hostile
/// server could otherwise write outside the folder the person chose.
fn check_name(name: &str, windows: bool) -> Result<(), &'static str> {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\\']) {
        return Err("refused: the name leads to another folder");
    }
    if name.chars().any(char::is_control) {
        return Err("refused: the name has control characters");
    }
    if name.contains(char::REPLACEMENT_CHARACTER) {
        return Err("the name is not UTF-8, so it cannot be asked for");
    }
    // Drive letters, streams, devices.
    if windows && !daemun_core::vfs::valid_local_name(name) {
        return Err("refused: Windows does not allow the name for a file");
    }
    Ok(())
}

/// The name of the file or folder at `path`. `None` for `/`, `.` and `..`, whose content then
/// goes straight into the target folder.
fn last_name(path: &str) -> Option<&str> {
    let name = path.trim_end_matches('/').rsplit('/').next();
    name.filter(|n| !matches!(*n, "" | "." | ".."))
}

fn not_utf8(path: &Path) -> Error {
    file_error(&path.display().to_string(), "the name is not Unicode")
}

/// Entries of a folder that were not copied. The rest still is, and the command fails at the
/// end, so that nobody takes the copy for a whole one.
#[derive(Default)]
struct LeftOut(usize);

impl LeftOut {
    fn add(&mut self, path: &str, why: &str) {
        eprintln!("left out {}: {}", printable(path), printable(why));
        self.0 += 1;
    }

    fn end(self) -> Result<(), Error> {
        match self.0 {
            0 => Ok(()),
            n => Err(Error::LeftOut(n)),
        }
    }
}

/// One line on the terminal that says how far a file has come.
struct Meter {
    name: String,
    total: Option<u64>,
    done: u64,
    began: Instant,
    shown: Instant,
}

impl Meter {
    fn new(path: &str, total: Option<u64>) -> Self {
        // A line that wraps cannot be written over. Asian characters may take two columns.
        let room = term::size()
            .map_or(80, |s| usize::from(s.cols))
            .saturating_sub(34);
        let mut width = 0;
        let name = printable(path);
        let end_of_path = name.char_indices().rev().take_while(|(_, c)| {
            width += if c.is_ascii() { 1 } else { 2 };
            width <= room
        });
        let start = end_of_path.last().map_or(name.len(), |(i, _)| i);
        let mut meter = Self {
            name: name[start..].to_string(),
            total,
            done: 0,
            began: Instant::now(),
            shown: Instant::now(),
        };
        meter.show();
        meter
    }

    fn add(&mut self, n: u64) {
        self.done += n;
        if self.shown.elapsed() > Duration::from_millis(200) {
            self.show();
        }
    }

    fn show(&mut self) {
        self.shown = Instant::now();
        let percent = match self.total {
            Some(total) if total > 0 => format!("{}%", (self.done * 100 / total).min(100)),
            _ => String::new(),
        };
        let rate = self.done as f64 / self.began.elapsed().as_secs_f64().max(0.001);
        let line = format!(
            "\r{percent:>4} {:>11} {:>11}/s  {}",
            amount(self.done as f64),
            amount(rate),
            self.name
        );
        // A transfer does not fail because the terminal went away.
        let _ = show(&line);
    }
}

impl Drop for Meter {
    /// The last state stays on the screen, and errors begin on a new line.
    fn drop(&mut self) {
        self.show();
        let _ = show("\n");
    }
}

fn amount(bytes: f64) -> String {
    let (mut n, mut unit) = (bytes, "B");
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        if n < 1024.0 {
            break;
        }
        (n, unit) = (n / 1024.0, next);
    }
    if unit == "B" {
        format!("{n:.0} B")
    } else {
        format!("{n:.1} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_from_the_server_stays_in_its_folder() {
        for bad in [
            "", ".", "..", "/etc", "a/b", "../a", "..\\a", "a\\b", "a\nb", "a\0",
        ] {
            assert!(check_name(bad, false).is_err(), "{bad:?}");
            assert!(check_name(bad, true).is_err(), "{bad:?}");
        }
        for windows_only in [
            "C:", "C:a", "a:stream", "NUL", "con.txt", "Lpt1", "a.", "a ", "a?",
        ] {
            assert!(check_name(windows_only, true).is_err(), "{windows_only:?}");
            assert!(check_name(windows_only, false).is_ok(), "{windows_only:?}");
        }
        for good in ["a.txt", "...a", ".hidden", "한글 이름.txt", "-r"] {
            assert!(check_name(good, true).is_ok(), "{good:?}");
        }
    }
}
