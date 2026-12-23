//! Audit log file: every `audit` tracing event as one JSON line, rotated daily, and queries
//! over it (docs/DESIGN.md §7.1). M2 owns this file.
//!
//! Files are `audit/audit-YYYY-MM-DD.jsonl`, dated in UTC. `AuditLayer` is the only writer;
//! `AuditLog` only reads.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use daemun_core::api::{AdminError, AdminResult, AuditEntry, AuditQuery};
use daemun_core::config::DataDir;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

pub const TARGET: &str = "audit";
const DEFAULT_LIMIT: usize = 500;
/// The most entries one query returns, whatever it asks for.
pub const MAX_LIMIT: usize = 5000;
/// Longest `target` and `detail` kept in an entry; longer text is cut (§7.1).
const MAX_FIELD: usize = 4096;
/// Lines longer than this are not audit entries this server wrote: skipped unread.
const MAX_LINE: usize = 64 * 1024;
const BLOCK: usize = 64 * 1024;
const DAY: u64 = 86_400;

#[derive(Clone)]
pub struct AuditLog {
    dir: PathBuf,
}

impl AuditLog {
    pub fn open(dir: &DataDir) -> anyhow::Result<Self> {
        Ok(Self {
            dir: dir.audit_dir(),
        })
    }

    /// Newest first. Lines that do not parse (such as one being written) are skipped.
    /// Each day's file is read backwards a block at a time and the walk stops at `limit`
    /// or at `from_unix`, so a big file costs time only as far as needed and memory only
    /// for what is returned.
    pub fn query(&self, q: &AuditQuery) -> AdminResult<Vec<AuditEntry>> {
        let limit = match q.limit {
            0 => DEFAULT_LIMIT,
            n => n.min(MAX_LIMIT),
        };
        let mut days = self.days().map_err(internal)?;
        days.sort_unstable_by(|a, b| b.cmp(a));
        let from_day = q.from_unix.map(|t| t / DAY);
        let to_day = q.to_unix.map(|t| t / DAY);
        // Bytes an entry passing the user/action filters must contain, as serde_json writes
        // them; lines without them are skipped unparsed, which is most of a big scan.
        let needles: Vec<Vec<u8>> = [("user", &q.user), ("action", &q.action)]
            .into_iter()
            .filter_map(|(k, v)| {
                let v = serde_json::to_string(v.as_ref()?).ok()?;
                Some(format!("\"{k}\":{v}").into_bytes())
            })
            .collect();
        let mut out = Vec::new();
        for day in days {
            if from_day.is_some_and(|f| day < f) || to_day.is_some_and(|t| day > t) {
                continue;
            }
            let file = match File::open(self.dir.join(file_name(day))) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(internal(e)),
            };
            let mut lines = BackLines::new(file).map_err(internal)?;
            // Appended in time order, so walking back goes from the newest.
            while let Some(line) = lines.next_line().map_err(internal)? {
                if !needles
                    .iter()
                    .all(|n| line.windows(n.len()).any(|w| w == n.as_slice()))
                {
                    continue;
                }
                let Ok(e) = serde_json::from_slice::<AuditEntry>(&line) else {
                    continue;
                };
                if q.from_unix.is_some_and(|f| e.time_unix < f) {
                    return Ok(out);
                }
                if !matches(q, &e) {
                    continue;
                }
                out.push(e);
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    /// Days (since the epoch, UTC) that have a file.
    fn days(&self) -> std::io::Result<Vec<u64>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut days = Vec::new();
        for ent in rd {
            if let Some(day) = ent?.file_name().to_str().and_then(parse_file_name) {
                days.push(day);
            }
        }
        Ok(days)
    }
}

/// Lines of a file from the last to the first, read a block at a time. Memory stays
/// within a block plus one line; a line over `MAX_LINE` is dropped as it is found.
struct BackLines {
    file: File,
    /// Bytes before this offset are still unread.
    pos: u64,
    /// The unread tail of the part read so far: whole lines after an unknown start.
    buf: Vec<u8>,
    /// The line being collected is too long: skip to its start.
    skipping: bool,
}

impl BackLines {
    fn new(file: File) -> std::io::Result<Self> {
        let pos = file.metadata()?.len();
        Ok(Self {
            file,
            pos,
            buf: Vec::new(),
            skipping: false,
        })
    }

    fn next_line(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        use std::io::{Read as _, Seek as _, SeekFrom};
        loop {
            // The last newline in `buf` that is not the final byte ends the line before it.
            let end = if self.buf.last() == Some(&b'\n') {
                self.buf.len() - 1
            } else {
                self.buf.len()
            };
            if let Some(i) = self.buf[..end].iter().rposition(|&b| b == b'\n') {
                let line = self.buf[i + 1..end].to_vec();
                self.buf.truncate(i + 1);
                if std::mem::take(&mut self.skipping) || line.is_empty() {
                    continue;
                }
                return Ok(Some(line));
            }
            if self.pos == 0 {
                // The first line of the file.
                let line = self.buf[..end].to_vec();
                self.buf.clear();
                if std::mem::take(&mut self.skipping) || line.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(line));
            }
            if end > MAX_LINE {
                // Keep the trailing newline marker only; the rest of the line is skipped.
                self.skipping = true;
                let nl = self.buf.last() == Some(&b'\n');
                self.buf.clear();
                if nl {
                    self.buf.push(b'\n');
                }
            }
            let n = BLOCK.min(self.pos as usize);
            self.pos -= n as u64;
            let mut block = vec![0; n];
            self.file.seek(SeekFrom::Start(self.pos))?;
            self.file.read_exact(&mut block)?;
            block.extend_from_slice(&self.buf);
            self.buf = block;
        }
    }
}

/// Cuts `s` to at most `max` bytes on a character boundary, marking the cut.
pub(crate) fn clip(s: &mut String, max: usize) {
    if s.len() > max {
        let mut at = max;
        while !s.is_char_boundary(at) {
            at -= 1;
        }
        let cut = s.len() - at;
        s.truncate(at);
        let _ = write!(s, "…(+{cut} bytes)");
    }
}

fn internal(e: impl std::fmt::Display) -> AdminError {
    AdminError::Internal(format!("reading the audit log: {e}").into())
}

fn matches(q: &AuditQuery, e: &AuditEntry) -> bool {
    q.from_unix.is_none_or(|f| e.time_unix >= f)
        && q.to_unix.is_none_or(|t| e.time_unix <= t)
        && q.user.as_ref().is_none_or(|u| e.user.as_ref() == Some(u))
        && q.action.as_ref().is_none_or(|a| &e.action == a)
}

tokio::task_local! {
    static ACTOR: String;
}

/// Runs `f` for `who`: admin operations audited meanwhile (peer `admin`) name them.
pub async fn acting<F: Future>(who: String, f: F) -> F::Output {
    ACTOR.scope(who, f).await
}

/// Writes `audit` events to the day's file. Give it a `filter_fn` on [`TARGET`] so the
/// console's log level never turns the audit log off.
pub struct AuditLayer {
    dir: PathBuf,
    file: Mutex<Option<(u64, File)>>,
}

impl AuditLayer {
    /// Creates the folder now, so a folder that cannot be written fails at startup.
    pub fn new(dir: &DataDir) -> anyhow::Result<Self> {
        let dir = dir.audit_dir();
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            file: Mutex::new(None),
        })
    }

    fn append(&self, entry: &AuditEntry) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(entry)?;
        line.push(b'\n');
        let day = entry.time_unix / DAY;
        let mut slot = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_none_or(|(d, _)| *d != day) {
            let f = open_append(&self.dir.join(file_name(day)))?;
            *slot = Some((day, f));
        }
        let (_, f) = slot.as_mut().expect("opened above");
        f.write_all(&line)
    }
}

fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

impl<S: Subscriber> Layer<S> for AuditLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if event.metadata().target() != TARGET {
            return;
        }
        let mut entry = entry_from(event, now_unix());
        if entry.peer.as_deref() == Some("admin") {
            let _ = ACTOR.try_with(|who| {
                entry.detail = Some(match entry.detail.take() {
                    Some(d) => format!("by {who}; {d}"),
                    None => format!("by {who}"),
                });
            });
        }
        if let Err(e) = self.append(&entry) {
            // Not through tracing: that could recurse into this layer.
            eprintln!("daemun: writing the audit log failed: {e}");
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Maps event fields: `action`/`op`, `user`, `peer`, `target`/`path`, `ok`, `detail`/`error`.
/// The message and any other field go to `detail`; an empty path is no target. Without `ok`,
/// WARN, ERROR and the `login-failed` op mean failure.
fn entry_from(event: &Event<'_>, time_unix: u64) -> AuditEntry {
    let mut v = Fields::default();
    event.record(&mut v);
    let level = *event.metadata().level();
    let failure = v.action.as_deref() == Some("login-failed");
    let mut detail = v.detail;
    let action = match (v.action, v.message) {
        (Some(a), msg) => {
            if let Some(m) = msg.filter(|m| !m.is_empty()) {
                detail = Some(match detail {
                    Some(d) => format!("{m}; {d}"),
                    None => m,
                });
            }
            a
        }
        (None, Some(m)) if !m.is_empty() => m,
        _ => "event".into(),
    };
    if !v.extra.is_empty() {
        detail = Some(match detail {
            Some(d) => format!("{d}; {}", v.extra),
            None => v.extra,
        });
    }
    detail = detail.filter(|d| !d.is_empty());
    let mut target = v.target.filter(|t| !t.is_empty());
    for f in [&mut target, &mut detail].into_iter().flatten() {
        clip(f, MAX_FIELD);
    }
    let mut action = action;
    clip(&mut action, 128);
    AuditEntry {
        time_unix,
        action,
        user: v.user,
        peer: v.peer,
        target,
        ok: v.ok.unwrap_or(level > Level::WARN && !failure),
        detail,
    }
}

#[derive(Default)]
struct Fields {
    message: Option<String>,
    action: Option<String>,
    user: Option<String>,
    peer: Option<String>,
    target: Option<String>,
    ok: Option<bool>,
    detail: Option<String>,
    extra: String,
}

impl Fields {
    fn set(&mut self, field: &Field, value: String) {
        let slot = match field.name() {
            "message" => &mut self.message,
            "action" | "op" => &mut self.action,
            "user" => &mut self.user,
            "peer" => &mut self.peer,
            "target" | "path" => &mut self.target,
            "detail" | "error" => &mut self.detail,
            other => {
                if !self.extra.is_empty() {
                    self.extra.push(' ');
                }
                let _ = write!(self.extra, "{other}={value}");
                return;
            }
        };
        *slot = Some(value);
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.set(field, value.to_owned());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        if field.name() == "ok" {
            self.ok = Some(value);
        } else {
            self.set(field, value.to_string());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        // `%x` arrives here as Display wrapped in Debug, so this prints it plainly.
        self.set(field, format!("{value:?}"));
    }
}

fn file_name(day: u64) -> String {
    let (y, m, d) = civil_from_days(day as i64);
    format!("audit-{y:04}-{m:02}-{d:02}.jsonl")
}

fn parse_file_name(name: &str) -> Option<u64> {
    let date = name.strip_prefix("audit-")?.strip_suffix(".jsonl")?;
    let mut it = date.splitn(3, '-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    u64::try_from(days_from_civil(y, m, d)).ok()
}

// Howard Hinnant's civil date algorithms (proleptic Gregorian, UTC).
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    /// Writes entries with chosen times through the layer's own append path.
    fn write(layer: &AuditLayer, entries: &[AuditEntry]) {
        for e in entries {
            layer.append(e).unwrap();
        }
    }

    fn entry(time_unix: u64, action: &str, user: &str) -> AuditEntry {
        AuditEntry {
            time_unix,
            action: action.into(),
            user: Some(user.into()),
            peer: None,
            target: None,
            ok: true,
            detail: None,
        }
    }

    fn back_lines(content: &[u8]) -> Vec<Vec<u8>> {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), content).unwrap();
        let mut r = BackLines::new(File::open(tmp.path()).unwrap()).unwrap();
        let mut out = Vec::new();
        while let Some(l) = r.next_line().unwrap() {
            out.push(l);
        }
        out
    }

    #[test]
    fn lines_come_back_last_first_across_blocks() {
        assert!(back_lines(b"").is_empty());
        assert_eq!(back_lines(b"a"), [b"a".to_vec()]);
        assert_eq!(back_lines(b"a\nb\n"), [b"b".to_vec(), b"a".to_vec()]);
        assert_eq!(back_lines(b"a\n\nb"), [b"b".to_vec(), b"a".to_vec()]);
        // Many lines over many blocks, in order and whole.
        let lines: Vec<String> = (0..50_000)
            .map(|i| format!("line {i:06} {}", "x".repeat(i % 97)))
            .collect();
        let got = back_lines(format!("{}\n", lines.join("\n")).as_bytes());
        assert_eq!(got.len(), lines.len());
        for (g, l) in got.iter().zip(lines.iter().rev()) {
            assert_eq!(g, l.as_bytes());
        }
    }

    #[test]
    fn overlong_lines_are_skipped_whole() {
        let huge = "y".repeat(MAX_LINE * 3 + 17);
        for content in [
            format!("first\n{huge}\nlast\n"),
            format!("{huge}\nlast"),
            format!("first\n{huge}"),
        ] {
            let got = back_lines(content.as_bytes());
            assert!(got.iter().all(|l| l.len() <= MAX_LINE), "{}", got.len());
            assert!(got.len() <= 2);
        }
        assert_eq!(
            back_lines(format!("first\n{huge}\nlast\n").as_bytes()),
            [b"last".to_vec(), b"first".to_vec()]
        );
    }

    #[test]
    fn long_fields_are_clipped() {
        let mut s = "가".repeat(3000);
        clip(&mut s, 4096);
        assert!(s.len() < 4096 + 20 && s.ends_with("bytes)"), "{}", s.len());
        let mut short = "ok".to_string();
        clip(&mut short, 4096);
        assert_eq!(short, "ok");
    }

    #[test]
    fn a_big_day_is_read_only_as_far_as_needed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path());
        let layer = AuditLayer::new(&dir).unwrap();
        let d0 = 20_000 * DAY;
        // About 40 MB in one day.
        let many: Vec<AuditEntry> = (0..300_000)
            .map(|i| AuditEntry {
                detail: Some("d".repeat(100)),
                ..entry(
                    d0 + i / 4,
                    "write",
                    if i % 1000 == 0 { "alice" } else { "bob" },
                )
            })
            .collect();
        write(&layer, &many);
        let log = AuditLog::open(&dir).unwrap();
        let started = std::time::Instant::now();
        let r = log
            .query(&AuditQuery {
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.len(), 10);
        assert_eq!(r[0].time_unix, d0 + 299_999 / 4);
        // Asking for more than the cap gets the cap.
        let r = log
            .query(&AuditQuery {
                limit: 1_000_000,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.len(), MAX_LIMIT);
        // `from` stops the walk early.
        let r = log
            .query(&AuditQuery {
                from_unix: Some(d0 + 74_990),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.len(), 40);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // A rare user over the whole file.
        let r = log
            .query(&AuditQuery {
                user: Some("alice".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(r.len(), 300);
    }

    #[test]
    fn dates_round_trip() {
        assert_eq!(file_name(0), "audit-1970-01-01.jsonl");
        // 2026-12-17
        assert_eq!(file_name(20_804), "audit-2026-12-17.jsonl");
        assert_eq!(parse_file_name("audit-2026-12-17.jsonl"), Some(20_804));
        assert_eq!(
            parse_file_name("audit-2024-02-29.jsonl")
                .map(file_name)
                .as_deref(),
            Some("audit-2024-02-29.jsonl")
        );
        assert_eq!(parse_file_name("daemun.2026-12-17.log"), None);
    }

    #[test]
    fn events_become_json_lines_the_query_reads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path());
        let subscriber = tracing_subscriber::registry().with(AuditLayer::new(&dir).unwrap());
        tracing::subscriber::with_default(subscriber, || {
            // The shape sftp.rs emits.
            let peer: std::net::SocketAddr = "10.0.0.5:5000".parse().unwrap();
            tracing::info!(target: "audit", user = %"alice", peer = %peer, op = "write", path = "/a.txt");
            tracing::warn!(target: "audit", action = "login", user = "bob", "bad password");
            // The shape ssh.rs emits for logins (M3).
            tracing::info!(target: "audit", user = %"carol", peer = %peer, op = "login-failed", path = "");
            tracing::info!(target: "daemun", "not audited");
        });

        let log = AuditLog::open(&dir).unwrap();
        let all = log.query(&AuditQuery::default()).unwrap();
        assert_eq!(all.len(), 3);
        let (failed, login, write) = (&all[0], &all[1], &all[2]);
        assert_eq!(failed.action, "login-failed");
        assert_eq!(failed.target, None);
        assert!(!failed.ok);
        assert_eq!(write.action, "write");
        assert_eq!(write.user.as_deref(), Some("alice"));
        assert_eq!(write.peer.as_deref(), Some("10.0.0.5:5000"));
        assert_eq!(write.target.as_deref(), Some("/a.txt"));
        assert!(write.ok);
        assert_eq!(write.detail, None);
        assert_eq!(login.action, "login");
        assert!(!login.ok);
        assert_eq!(login.detail.as_deref(), Some("bad password"));

        let files: Vec<_> = std::fs::read_dir(dir.audit_dir()).unwrap().collect();
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn query_filters_newest_first_with_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path());
        let layer = AuditLayer::new(&dir).unwrap();
        let d0 = 20_000 * DAY;
        write(
            &layer,
            &[
                entry(d0 + 10, "login", "alice"),
                entry(d0 + 20, "write", "bob"),
                entry(d0 + DAY + 5, "write", "alice"),
                entry(d0 + 2 * DAY + 5, "read", "alice"),
            ],
        );
        // A line cut off mid-write.
        let mut f = open_append(&dir.audit_dir().join(file_name(20_002))).unwrap();
        f.write_all(b"{\"time_unix\":").unwrap();

        let log = AuditLog::open(&dir).unwrap();
        let times = |q: AuditQuery| -> Vec<u64> {
            log.query(&q)
                .unwrap()
                .iter()
                .map(|e| e.time_unix - d0)
                .collect()
        };
        assert_eq!(times(AuditQuery::default()), [2 * DAY + 5, DAY + 5, 20, 10]);
        assert_eq!(
            times(AuditQuery {
                user: Some("alice".into()),
                ..Default::default()
            }),
            [2 * DAY + 5, DAY + 5, 10]
        );
        assert_eq!(
            times(AuditQuery {
                action: Some("write".into()),
                ..Default::default()
            }),
            [DAY + 5, 20]
        );
        assert_eq!(
            times(AuditQuery {
                from_unix: Some(d0 + 15),
                to_unix: Some(d0 + DAY + 5),
                ..Default::default()
            }),
            [DAY + 5, 20]
        );
        assert_eq!(
            times(AuditQuery {
                limit: 2,
                ..Default::default()
            }),
            [2 * DAY + 5, DAY + 5]
        );
    }

    #[test]
    fn query_on_a_missing_folder_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let log = AuditLog::open(&DataDir::new(tmp.path().join("none"))).unwrap();
        assert!(log.query(&AuditQuery::default()).unwrap().is_empty());
    }
}
