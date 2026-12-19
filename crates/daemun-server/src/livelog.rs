//! The live log (docs/DESIGN.md §21): the last few thousand log lines in memory, sent on to
//! whoever watches (the web console's log page, `daemun log tail -f`), and the log level,
//! which can be raised for a while to see what a remote server says.
//!
//! The layer is installed by the `daemun` binary (`logging.rs`); this module keeps it, so
//! the control pipe and the web console can reach it.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use daemun_core::api::{LogFilter, LogLevelInfo, LogLine};
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

/// Lines kept in memory.
pub const RING: usize = 5000;
/// Longest message and field value a live log line keeps; the log file has them whole
/// (up to its daily limit).
const MAX_MESSAGE: usize = 8 * 1024;
const MAX_FIELD: usize = 2 * 1024;

type Reload = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub struct Hub {
    ring: Mutex<VecDeque<Arc<LogLine>>>,
    seq: AtomicU64,
    tx: broadcast::Sender<Arc<LogLine>>,
    level: Mutex<Level>,
    reload: OnceLock<Reload>,
}

struct Level {
    /// The level the server started with (`DAEMUN_LOG`, or the default).
    base: String,
    /// A level set at run time, and when it goes back to `base`.
    current: Option<(String, Option<SystemTime>)>,
    /// Bumped on each change, so an older timer does not undo a newer change.
    generation: u64,
}

static HUB: OnceLock<Hub> = OnceLock::new();

pub fn hub() -> &'static Hub {
    HUB.get_or_init(|| Hub {
        ring: Mutex::new(VecDeque::with_capacity(RING)),
        seq: AtomicU64::new(0),
        tx: broadcast::channel(1024).0,
        level: Mutex::new(Level {
            base: String::new(),
            current: None,
            generation: 0,
        }),
        reload: OnceLock::new(),
    })
}

/// Short names for the parts of Daemun an admin may want more detail on.
fn expand(spec: &str) -> String {
    spec.split(',')
        .map(|d| {
            let d = d.trim();
            let (target, level) = d.split_once('=').unwrap_or((d, ""));
            let target = match target {
                "remote" => "daemun_server::remote",
                "ftp" => "daemun_server::remote::ftp,suppaftp",
                "sftp" => "daemun_server::remote::sftp",
                "ssh" => "daemun_server::ssh,russh",
                "web" => "daemun_web",
                t => t,
            };
            if level.is_empty() {
                target.to_string()
            } else {
                target
                    .split(',')
                    .map(|t| format!("{t}={level}"))
                    .collect::<Vec<_>>()
                    .join(",")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The FTP library logs each answer as a list of byte values (`CC IN: [50, 50, 48, ...]`);
/// shown as the text it is (`CC IN: 220 Welcome`).
fn readable(message: &str) -> std::borrow::Cow<'_, str> {
    let Some(list) = message
        .strip_prefix("CC IN: [")
        .and_then(|m| m.strip_suffix(']'))
    else {
        return std::borrow::Cow::Borrowed(message);
    };
    let bytes: Option<Vec<u8>> = list.split(',').map(|b| b.trim().parse().ok()).collect();
    match bytes {
        Some(b) => std::borrow::Cow::Owned(format!(
            "CC IN: {}",
            String::from_utf8_lossy(&b).trim_end_matches(['\r', '\n'])
        )),
        None => std::borrow::Cow::Borrowed(message),
    }
}

/// Hides what follows `PASS` and `ACCT` in an FTP command line: the FTP library traces every
/// command it sends, the login included.
pub fn redact(line: &str) -> std::borrow::Cow<'_, str> {
    let mut out = std::borrow::Cow::Borrowed(line);
    for cmd in ["PASS ", "ACCT "] {
        let mut from = 0;
        while let Some(at) = out[from..].find(cmd).map(|i| i + from) {
            let starts_word = at == 0 || !out.as_bytes()[at - 1].is_ascii_alphanumeric();
            let value = at + cmd.len();
            let end = value_end(&out, at, value);
            if starts_word && end > value && &out[value..end] != "***" {
                let mut s = out.into_owned();
                s.replace_range(value..end, "***");
                out = std::borrow::Cow::Owned(s);
            }
            from = value;
        }
    }
    out
}

/// Where the secret that starts at `value` ends. As plain text (the FTP library's own trace
/// line) it runs to the end of the line, `"` included, since a password may hold one. Inside a
/// quoted Debug string it ends at the closing quote: a `"` of the password is escaped there.
fn value_end(line: &str, at: usize, value: usize) -> usize {
    let quoted = |s: &str| {
        let mut inside = false;
        let mut escaped = false;
        for c in s.chars() {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => inside = !inside,
                _ => {}
            }
        }
        inside
    };
    let bytes = line.as_bytes();
    let inside = quoted(&line[line[..at].rfind(['\r', '\n']).map_or(0, |i| i + 1)..at]);
    let mut i = value;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' | b'\n' => return i,
            b'\\' if inside => i += 1,
            b'"' if inside => return i,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

impl Hub {
    /// Called once by the logging setup: `reload` swaps the filter of every log output.
    pub fn set_reloader(&self, base: &str, reload: Reload) {
        self.level.lock().expect("level lock").base = base.to_string();
        let _ = self.reload.set(reload);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<LogLine>> {
        self.tx.subscribe()
    }

    fn push(&self, mut line: LogLine) {
        line.seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let line = Arc::new(line);
        {
            let mut ring = self.ring.lock().expect("ring lock");
            if ring.len() == RING {
                ring.pop_front();
            }
            ring.push_back(line.clone());
        }
        let _ = self.tx.send(line);
    }

    /// Lines after `after` that pass `filter`, oldest first, at most `limit`
    /// (the newest ones when there are more).
    pub fn since(&self, after: u64, filter: &LogFilter, limit: usize) -> Vec<Arc<LogLine>> {
        let ring = self.ring.lock().expect("ring lock");
        let mut out: Vec<Arc<LogLine>> = ring
            .iter()
            .rev()
            .take_while(|l| l.seq > after)
            .filter(|l| matches(l, filter))
            .take(limit)
            .cloned()
            .collect();
        out.reverse();
        out
    }

    /// The highest line number so far.
    pub fn last_seq(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }

    pub fn level(&self) -> LogLevelInfo {
        let l = self.level.lock().expect("level lock");
        let (spec, until) = match &l.current {
            Some((s, until)) => (s.clone(), *until),
            None => (l.base.clone(), None),
        };
        LogLevelInfo {
            spec,
            base: l.base.clone(),
            until_unix: until.map(|t| t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())),
            changeable: self.reload.get().is_some(),
        }
    }

    /// Sets the level (`remote=debug`, short names expanded) on top of the starting one,
    /// for `duration` or until changed again. `None` goes back to the starting level.
    pub fn set_level(
        &'static self,
        spec: Option<&str>,
        duration: Option<Duration>,
    ) -> Result<LogLevelInfo, String> {
        let reload = self
            .reload
            .get()
            .ok_or("the log level cannot be changed: logging was not set up by the server")?;
        let generation = {
            let mut l = self.level.lock().expect("level lock");
            match spec
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "default")
            {
                None => {
                    reload(&l.base)?;
                    l.current = None;
                }
                Some(spec) => {
                    let full = format!("{},{}", l.base, expand(spec));
                    reload(&full)?;
                    l.current = Some((spec.to_string(), duration.map(|d| SystemTime::now() + d)));
                }
            }
            l.generation += 1;
            l.generation
        };
        tracing::info!(target: "audit", user = "", peer = "admin", op = "log-level", path = %spec.unwrap_or("default"), minutes = duration.map(|d| d.as_secs() / 60));
        if let Some(d) = duration
            && tokio::runtime::Handle::try_current().is_ok()
        {
            tokio::spawn(async move {
                tokio::time::sleep(d).await;
                let stale = self.level.lock().expect("level lock").generation != generation;
                if !stale {
                    let _ = self.set_level(None, None);
                    tracing::info!("log level back to the starting level");
                }
            });
        }
        Ok(self.level())
    }
}

/// Does `line` pass `filter`? Levels are minimums; the rest match fields, ignoring case.
pub fn matches(line: &LogLine, f: &LogFilter) -> bool {
    let rank = |l: &str| match l.to_ascii_uppercase().as_str() {
        "ERROR" => 5,
        "WARN" => 4,
        "INFO" => 3,
        "DEBUG" => 2,
        _ => 1,
    };
    if let Some(min) = &f.level
        && rank(&line.level) < rank(min)
    {
        return false;
    }
    let field = |name: &str, want: &Option<String>| match want.as_deref().filter(|w| !w.is_empty())
    {
        None => true,
        Some(w) => line
            .fields
            .get(name)
            .is_some_and(|v| v.eq_ignore_ascii_case(w)),
    };
    if !(field("share", &f.share) && field("user", &f.user) && field("agent", &f.agent)) {
        return false;
    }
    match f.text.as_deref().filter(|t| !t.is_empty()) {
        None => true,
        Some(t) => {
            let t = t.to_lowercase();
            line.message.to_lowercase().contains(&t)
                || line.target.to_lowercase().contains(&t)
                || line.fields.values().any(|v| v.to_lowercase().contains(&t))
        }
    }
}

/// The tracing layer that feeds the hub.
pub struct LiveLayer;

/// Fields of a span, kept so events inside it carry them (`share`, `user`, ...).
struct SpanFields(BTreeMap<String, String>);

#[derive(Default)]
struct Collect {
    message: String,
    fields: BTreeMap<String, String>,
}

impl Visit for Collect {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields
                .insert(field.name().to_string(), value.to_string());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let mut s = String::new();
        let _ = write!(s, "{value:?}");
        if field.name() == "message" {
            self.message = s;
        } else {
            self.fields.insert(field.name().to_string(), s);
        }
    }
}

impl<S> Layer<S> for LiveLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut c = Collect::default();
        attrs.record(&mut c);
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(SpanFields(c.fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let mut c = Collect::default();
        values.record(&mut c);
        if let Some(span) = ctx.span(id)
            && let Some(f) = span.extensions_mut().get_mut::<SpanFields>()
        {
            f.0.extend(c.fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut c = Collect::default();
        event.record(&mut c);
        // Fields of the spans around the event, the innermost winning.
        let mut fields = BTreeMap::new();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                if let Some(f) = span.extensions().get::<SpanFields>() {
                    fields.extend(f.0.clone());
                }
            }
        }
        fields.extend(c.fields);
        // `log` records (the FTP library's) carry their target in `log.target`.
        let target = fields
            .remove("log.target")
            .unwrap_or_else(|| meta.target().to_string());
        fields.retain(|k, _| !k.starts_with("log."));
        // The ring holds RING lines; capping each keeps it within a few tens of MB.
        let mut message = redact(&readable(&c.message)).into_owned();
        crate::audit::clip(&mut message, MAX_MESSAGE);
        for v in fields.values_mut() {
            if let std::borrow::Cow::Owned(r) = redact(v) {
                *v = r;
            }
            crate::audit::clip(v, MAX_FIELD);
        }
        hub().push(LogLine {
            seq: 0,
            time_ms: now_ms(),
            level: meta.level().to_string(),
            target,
            message,
            fields,
        });
    }
}

/// A writer for the console and log file that hides FTP passwords the same way.
pub struct RedactWriter<W>(pub W);

impl<W: std::io::Write> std::io::Write for RedactWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        match redact(&text) {
            std::borrow::Cow::Borrowed(_) => self.0.write_all(buf)?,
            std::borrow::Cow::Owned(r) => self.0.write_all(r.as_bytes())?,
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Wraps a `MakeWriter` so everything it writes goes through `RedactWriter`.
pub struct Redacting<M>(pub M);

impl<'a, M: tracing_subscriber::fmt::MakeWriter<'a>> tracing_subscriber::fmt::MakeWriter<'a>
    for Redacting<M>
{
    type Writer = RedactWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactWriter(self.0.make_writer())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ftp_passwords_are_hidden() {
        assert_eq!(redact("CC OUT: PASS hunter2"), "CC OUT: PASS ***");
        assert_eq!(redact("CC OUT: ACCT acme\nnext"), "CC OUT: ACCT ***\nnext");
        assert_eq!(
            redact("log \"CC OUT: PASS a b\" end"),
            "log \"CC OUT: PASS ***\" end"
        );
        // A `"` in the password: plain text hides to the end of the line, a quoted
        // Debug string (where the quote is escaped) to its closing quote.
        assert_eq!(redact("CC OUT: PASS ab\"cd"), "CC OUT: PASS ***");
        assert_eq!(
            redact("CC OUT: PASS ab\"cd\nnext"),
            "CC OUT: PASS ***\nnext"
        );
        assert_eq!(
            redact(r#"err="CC OUT: PASS ab\"cd" end"#),
            r#"err="CC OUT: PASS ***" end"#
        );
        assert_eq!(redact("BYPASS this"), "BYPASS this");
        assert_eq!(redact("PASS ***"), "PASS ***");
    }

    #[test]
    fn ftp_answers_read_as_text() {
        assert_eq!(
            readable("CC IN: [50, 50, 48, 32, 104, 105, 13, 10]"),
            "CC IN: 220 hi"
        );
        assert_eq!(readable("CC IN: [x]"), "CC IN: [x]");
        assert_eq!(readable("CC OUT: NOOP"), "CC OUT: NOOP");
    }

    #[test]
    fn short_names_expand() {
        assert_eq!(expand("remote=debug"), "daemun_server::remote=debug");
        assert_eq!(
            expand("ftp=trace, warn"),
            "daemun_server::remote::ftp=trace,suppaftp=trace,warn"
        );
    }

    #[test]
    fn filters_by_level_field_and_text() {
        let line = LogLine {
            seq: 1,
            time_ms: 0,
            level: "WARN".into(),
            target: "daemun_server::remote::health".into(),
            message: "remote share unavailable".into(),
            fields: [("share".to_string(), "NAS".to_string())].into(),
        };
        let f = |level: Option<&str>, share: Option<&str>, text: Option<&str>| LogFilter {
            level: level.map(Into::into),
            share: share.map(Into::into),
            text: text.map(Into::into),
            ..Default::default()
        };
        assert!(matches(
            &line,
            &f(Some("warn"), Some("nas"), Some("UNAVAIL"))
        ));
        assert!(!matches(&line, &f(Some("error"), None, None)));
        assert!(!matches(&line, &f(None, Some("box"), None)));
        assert!(matches(&line, &f(Some("info"), Some(""), None)));
    }
}
