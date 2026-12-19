//! The audit and server log files on disk (docs/DESIGN.md §7.1): the server log writer,
//! which starts a new file each UTC day and whenever the current one reaches its size, sizes
//! for the console, and removing files older than the kept window or past the size limit,
//! by hand or every hour as `[retention]` says.
//!
//! Only names this module recognises are touched: `audit/audit-YYYY-MM-DD.jsonl` and
//! `logs/daemun.YYYY-MM-DD.log`, `logs/daemun.YYYY-MM-DD.N.log` (the day's later parts).
//! Today's files are never removed for age, and the newest file never for size.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use daemun_core::api::{LogKind, LogUsage, PruneResult};
use daemun_core::config::DataDir;

use crate::audit::{civil_from_days, days_from_civil};

const DAY: u64 = 86_400;

fn folder(dir: &DataDir, kind: LogKind) -> PathBuf {
    match kind {
        LogKind::Audit => dir.audit_dir(),
        LogKind::Server => dir.log_dir(),
    }
}

/// The UTC day a file of `kind` holds and its part within the day, from its name.
fn parse_name(kind: LogKind, name: &str) -> Option<(u64, u32)> {
    let (date, part) = match kind {
        LogKind::Audit => (name.strip_prefix("audit-")?.strip_suffix(".jsonl")?, 0),
        LogKind::Server => {
            let rest = name.strip_prefix("daemun.")?.strip_suffix(".log")?;
            match rest.split_once('.') {
                None => (rest, 0),
                Some((date, n)) => {
                    // Parts are written 1, 2, ...: no sign, no leading zero, not 0.
                    if n.is_empty() || n.starts_with('0') || !n.bytes().all(|b| b.is_ascii_digit())
                    {
                        return None;
                    }
                    (date, n.parse().ok()?)
                }
            }
        }
    };
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = date[..4].parse().ok()?;
    let m: u32 = date[5..7].parse().ok()?;
    let d: u32 = date[8..].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((u64::try_from(days_from_civil(y, m, d)).ok()?, part))
}

fn date(day: u64) -> String {
    let (y, m, d) = civil_from_days(day as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `daemun.YYYY-MM-DD.log` for a day's first part, `daemun.YYYY-MM-DD.N.log` after it.
fn server_log_name(day: u64, part: u32) -> String {
    match part {
        0 => format!("daemun.{}.log", date(day)),
        n => format!("daemun.{}.{n}.log", date(day)),
    }
}

fn today() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / DAY)
}

struct LogFile {
    day: u64,
    part: u32,
    path: PathBuf,
    size: u64,
}

/// Every recognised file of `kind`, oldest first.
fn files_in(folder: &Path, kind: LogKind) -> std::io::Result<Vec<LogFile>> {
    let rd = match std::fs::read_dir(folder) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for ent in rd {
        let ent = ent?;
        let Some((day, part)) = ent.file_name().to_str().and_then(|n| parse_name(kind, n)) else {
            continue;
        };
        let meta = ent.metadata()?;
        if meta.is_file() {
            out.push(LogFile {
                day,
                part,
                path: ent.path(),
                size: meta.len(),
            });
        }
    }
    out.sort_unstable_by_key(|f| (f.day, f.part));
    Ok(out)
}

fn files(dir: &DataDir, kind: LogKind) -> std::io::Result<Vec<LogFile>> {
    files_in(&folder(dir, kind), kind)
}

pub fn usage(
    dir: &DataDir,
    kind: LogKind,
    keep_days: u32,
    max_mb: u32,
) -> std::io::Result<LogUsage> {
    let files = files(dir, kind)?;
    Ok(LogUsage {
        files: files.len(),
        bytes: files.iter().map(|f| f.size).sum(),
        oldest: files.first().map(|f| date(f.day)),
        keep_days,
        max_mb,
    })
}

fn remove(files: impl IntoIterator<Item = LogFile>) -> std::io::Result<PruneResult> {
    let mut done = PruneResult::default();
    for f in files {
        match std::fs::remove_file(&f.path) {
            Ok(()) => {
                done.files += 1;
                done.bytes += f.size;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

/// Removes files of `kind` whose day is `keep_days` or more days before today, so
/// `keep_days = 1` leaves today only. 0 is refused: it would take today's files too.
pub fn prune(dir: &DataDir, kind: LogKind, keep_days: u32) -> std::io::Result<PruneResult> {
    prune_before(dir, kind, keep_days, today())
}

fn prune_before(
    dir: &DataDir,
    kind: LogKind,
    keep_days: u32,
    today: u64,
) -> std::io::Result<PruneResult> {
    if keep_days == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "keep at least 1 day",
        ));
    }
    let first_kept = today.saturating_sub(u64::from(keep_days) - 1);
    remove(files(dir, kind)?.into_iter().filter(|f| f.day < first_kept))
}

/// Removes the oldest files of `kind` until all of them fit in `max_bytes`. The newest file,
/// the one being written, stays; earlier parts of today go like any other.
pub fn prune_to_size(dir: &DataDir, kind: LogKind, max_bytes: u64) -> std::io::Result<PruneResult> {
    let mut files = files(dir, kind)?;
    let mut total: u64 = files.iter().map(|f| f.size).sum();
    files.pop(); // the newest
    let mut doomed = Vec::new();
    for f in files {
        if total <= max_bytes {
            break;
        }
        total -= f.size;
        doomed.push(f);
    }
    remove(doomed)
}

/// The server log writer for the fmt layer: appends to today's newest part, and starts
/// the next part before a write would take it past `max_bytes` (0: one file a day). A part
/// holds whole lines: tracing hands over one event per write.
#[derive(Clone)]
pub struct ServerLogFiles {
    folder: PathBuf,
    /// Changed at run time through `set_server_log_file_max` once installed.
    max_bytes: Arc<AtomicU64>,
    current: Arc<Mutex<Option<Current>>>,
}

/// The limit of the writer the process logs through, once `install`ed.
static ACTIVE_MAX: OnceLock<Arc<AtomicU64>> = OnceLock::new();

/// Applies `[retention] log_file_max_mb` to the running writer: the next line already
/// follows it. Nothing to do in a process that writes no log file.
pub fn set_server_log_file_max(bytes: u64) {
    if let Some(m) = ACTIVE_MAX.get() {
        m.store(bytes, Ordering::Relaxed);
    }
}

struct Current {
    day: u64,
    part: u32,
    file: File,
    size: u64,
}

impl ServerLogFiles {
    /// Creates the folder now, so a folder that cannot be written fails at startup.
    pub fn new(dir: &DataDir, max_bytes: u64) -> std::io::Result<Self> {
        let folder = dir.log_dir();
        std::fs::create_dir_all(&folder)?;
        Ok(Self {
            folder,
            max_bytes: Arc::new(AtomicU64::new(max_bytes)),
            current: Arc::new(Mutex::new(None)),
        })
    }

    /// Makes this the writer `set_server_log_file_max` adjusts. The first one wins.
    pub fn install(self) -> Self {
        let _ = ACTIVE_MAX.set(self.max_bytes.clone());
        self
    }

    fn open(&self, day: u64, part: u32) -> std::io::Result<Current> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.folder.join(server_log_name(day, part)))?;
        let size = file.metadata()?.len();
        Ok(Current {
            day,
            part,
            file,
            size,
        })
    }

    fn write_line(&self, buf: &[u8], day: u64) -> std::io::Result<()> {
        let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_none_or(|c| c.day != day) {
            // A new day, or the first line since start: carry on in the day's last part.
            let last = files_in(&self.folder, LogKind::Server)?
                .into_iter()
                .filter(|f| f.day == day)
                .map(|f| f.part)
                .max()
                .unwrap_or(0);
            *slot = Some(self.open(day, last)?);
        }
        let cur = slot.as_mut().expect("opened above");
        let max = self.max_bytes.load(Ordering::Relaxed);
        if max > 0 && cur.size > 0 && cur.size + buf.len() as u64 > max {
            *cur = self.open(day, cur.part + 1)?;
        }
        cur.file.write_all(buf)?;
        cur.size += buf.len() as u64;
        Ok(())
    }
}

pub struct ServerLogWriter(ServerLogFiles);

impl std::io::Write for ServerLogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write_line(buf, today())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ServerLogFiles {
    type Writer = ServerLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        ServerLogWriter(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> u64 {
        parse_name(LogKind::Audit, &format!("audit-{s}.jsonl"))
            .unwrap()
            .0
    }

    #[test]
    fn names_and_days() {
        let d = day("2026-12-19");
        assert_eq!(date(d), "2026-12-19");
        assert_eq!(
            parse_name(LogKind::Server, "daemun.2026-12-19.log"),
            Some((d, 0))
        );
        assert_eq!(
            parse_name(LogKind::Server, "daemun.2026-12-19.12.log"),
            Some((d, 12))
        );
        assert_eq!(server_log_name(d, 0), "daemun.2026-12-19.log");
        assert_eq!(server_log_name(d, 3), "daemun.2026-12-19.3.log");
        for bad in [
            "audit-2026-12-19.jsonl.bak",
            "daemun.log",
            "restart.log",
            "daemun.2026-13-01.log",
            "daemun.2026-1-01.log",
            "daemun.2026-12-19..log",
            "daemun.2026-12-19.0.log",
            "daemun.2026-12-19.01.log",
            "daemun.2026-12-19.x.log",
            "daemun.2026-12-19.-1.log",
        ] {
            assert_eq!(parse_name(LogKind::Server, bad), None, "{bad}");
        }
        assert_eq!(parse_name(LogKind::Audit, "daemun.2026-12-19.log"), None);
    }

    #[test]
    fn keeps_the_window_and_foreign_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().to_path_buf());
        let logs = dir.log_dir();
        std::fs::create_dir_all(&logs).unwrap();
        let today = day("2026-12-19");
        for back in 0..5 {
            std::fs::write(logs.join(server_log_name(today - back, 0)), "xx").unwrap();
        }
        std::fs::write(logs.join(server_log_name(today - 4, 1)), "xx").unwrap();
        std::fs::write(logs.join("restart.log"), "keep").unwrap();
        std::fs::write(logs.join("update.log"), "keep").unwrap();

        assert!(prune_before(&dir, LogKind::Server, 0, today).is_err());
        let r = prune_before(&dir, LogKind::Server, 3, today).unwrap();
        assert_eq!(r, PruneResult { files: 3, bytes: 6 });
        let u = usage(&dir, LogKind::Server, 3, 0).unwrap();
        assert_eq!((u.files, u.bytes), (3, 6));
        assert_eq!(u.oldest.as_deref(), Some("2026-12-17"));
        assert!(logs.join("restart.log").exists() && logs.join("update.log").exists());

        let r = prune_before(&dir, LogKind::Server, 1, today).unwrap();
        assert_eq!(r.files, 2);
        assert!(logs.join("daemun.2026-12-19.log").exists());
        // Nothing there: nothing to do.
        assert_eq!(
            usage(&dir, LogKind::Audit, 0, 0).unwrap(),
            LogUsage::default()
        );
    }

    #[test]
    fn size_limit_takes_the_oldest_files_but_not_the_newest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().to_path_buf());
        let logs = dir.log_dir();
        std::fs::create_dir_all(&logs).unwrap();
        let today = day("2026-12-19");
        // Yesterday, then today in three parts.
        for (d, part) in [(today - 1, 0), (today, 0), (today, 1), (today, 2)] {
            std::fs::write(logs.join(server_log_name(d, part)), vec![b'x'; 100]).unwrap();
        }
        let r = prune_to_size(&dir, LogKind::Server, 250).unwrap();
        assert_eq!(
            r,
            PruneResult {
                files: 2,
                bytes: 200
            }
        );
        let left: Vec<_> = files(&dir, LogKind::Server)
            .unwrap()
            .iter()
            .map(|f| (f.day, f.part))
            .collect();
        assert_eq!(left, [(today, 1), (today, 2)]);
        // The newest alone over the limit: kept.
        let r = prune_to_size(&dir, LogKind::Server, 10).unwrap();
        assert_eq!(r.files, 1);
        assert!(logs.join(server_log_name(today, 2)).exists());
    }

    #[test]
    fn the_writer_starts_a_new_part_at_the_size_and_a_new_file_each_day() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().to_path_buf());
        let logs = dir.log_dir();
        let d = day("2026-12-19");
        let w = ServerLogFiles::new(&dir, 25).unwrap();
        for _ in 0..5 {
            w.write_line(b"0123456789\n", d).unwrap();
        }
        let read = |name: String| std::fs::read_to_string(logs.join(name)).unwrap();
        assert_eq!(read(server_log_name(d, 0)), "0123456789\n".repeat(2));
        assert_eq!(read(server_log_name(d, 1)), "0123456789\n".repeat(2));
        assert_eq!(read(server_log_name(d, 2)), "0123456789\n");
        // A line longer than the limit still goes whole, into a part of its own.
        w.write_line(&[b'y'; 40], d).unwrap();
        assert_eq!(read(server_log_name(d, 3)).len(), 40);
        // The next day starts at its first file.
        w.write_line(b"tomorrow\n", d + 1).unwrap();
        assert_eq!(read(server_log_name(d + 1, 0)), "tomorrow\n");
        // After a restart the writer carries on in the day's last part.
        let again = ServerLogFiles::new(&dir, 25).unwrap();
        again.write_line(b"z\n", d).unwrap();
        assert!(
            read(server_log_name(d, 3)).ends_with("z\n") || read(server_log_name(d, 4)) == "z\n"
        );
        assert!(!logs.join(server_log_name(d, 5)).exists());
    }
}
