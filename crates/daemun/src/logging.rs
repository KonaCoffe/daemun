//! Console output, the daily log file `logs/daemun.YYYY-MM-DD.log`, the audit log and the
//! live log (docs/DESIGN.md §21). M2 owns this file.

use daemun_core::config::DataDir;
use daemun_core::term;
use daemun_server::audit::{self, AuditLayer};
use daemun_server::livelog::{self, LiveLayer, Redacting};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::filter::{EnvFilter, filter_fn};
use tracing_subscriber::fmt::FormatFields;
use tracing_subscriber::fmt::format::{DefaultFields, Writer};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::{Layer, fmt, reload};

/// The default field format under a type of its own. Span fields are formatted once per
/// formatter type and kept; with the console's type, the log file would get its colours.
struct FileFields(DefaultFields);

impl<'w> FormatFields<'w> for FileFields {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'w>, fields: R) -> std::fmt::Result {
        self.0.format_fields(writer, fields)
    }
}

const KEEP_LOG_FILES: usize = 30;
const DEFAULT_LEVEL: &str = "info,russh=warn";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Admin commands: console only, nothing written to the data folder.
    Console,
    /// `daemun run`: console, log file, audit log and live log.
    Foreground,
    /// Under the SCM there is no console: log file, audit log and live log.
    Service,
}

fn base_level() -> String {
    std::env::var("DAEMUN_LOG")
        .ok()
        .filter(|s| EnvFilter::try_new(s).is_ok())
        .unwrap_or_else(|| DEFAULT_LEVEL.into())
}

/// A filter that can be swapped at run time (`daemun log level`), and how to swap it.
type Swap = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

fn swappable<S>(spec: &str) -> (reload::Layer<EnvFilter, S>, Swap)
where
    S: 'static,
{
    let (layer, handle) = reload::Layer::new(EnvFilter::new(spec));
    let swap: Swap = Box::new(move |spec: &str| {
        let f = EnvFilter::try_new(spec).map_err(|e| format!("'{spec}': {e}"))?;
        handle.reload(f).map_err(|e| e.to_string())
    });
    (layer, swap)
}

pub fn init(dir: &DataDir, mode: Mode) {
    let base = base_level();
    let mut swaps: Vec<Swap> = Vec::new();

    let console = (mode != Mode::Service).then(|| {
        let (filter, swap) = swappable(&base);
        swaps.push(swap);
        fmt::layer()
            .with_ansi(term::colors(term::Stream::Stdout))
            .with_writer(Redacting(std::io::stdout))
            .with_filter(filter)
    });
    let (files, audit, problem) = match mode {
        Mode::Console => (None, None, None),
        Mode::Foreground | Mode::Service => match file_layers(dir) {
            Ok((f, a)) => (Some(f), Some(a), None),
            Err(e) => (None, None, Some(e)),
        },
    };
    let file_log = files.map(|w| {
        let (filter, swap) = swappable(&base);
        swaps.push(swap);
        fmt::layer()
            .with_ansi(false)
            .fmt_fields(FileFields(DefaultFields::new()))
            .with_writer(Redacting(w))
            .with_filter(filter)
    });
    let live = (mode != Mode::Console).then(|| {
        let (filter, swap) = swappable(&base);
        swaps.push(swap);
        LiveLayer.with_filter(filter)
    });
    // Its own filter, so neither DAEMUN_LOG nor a run-time level turns the audit log off.
    let audit = audit.map(|a| a.with_filter(filter_fn(|m| m.target() == audit::TARGET)));
    let subscriber = tracing_subscriber::registry()
        .with(console)
        .with(file_log)
        .with(live)
        .with(audit);
    let _ = tracing::subscriber::set_global_default(subscriber);
    // `log` records (the FTP library's) at every level: the filters above decide, so a
    // level raised at run time reaches them too.
    let _ = tracing_log::LogTracer::init();
    if mode != Mode::Console {
        livelog::hub().set_reloader(
            &base,
            Box::new(move |spec| swaps.iter().try_for_each(|s| s(spec))),
        );
    }
    if let Some(e) = problem {
        tracing::warn!(
            data_dir = %dir.path().display(),
            "no log file or audit log, logging to the console only: {e:#}"
        );
    }
}

fn file_layers(dir: &DataDir) -> anyhow::Result<(RollingFileAppender, AuditLayer)> {
    let logs = dir.log_dir();
    std::fs::create_dir_all(&logs)?;
    let files = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("daemun")
        .filename_suffix("log")
        .max_log_files(KEEP_LOG_FILES)
        .build(&logs)?;
    Ok((files, AuditLayer::new(dir)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemun_core::api::LogFilter;

    /// The only test that sets up logging: a process has one global subscriber.
    #[test]
    fn a_raised_level_reaches_the_live_log_and_passwords_never_do() {
        let data = tempfile::tempdir().unwrap();
        let dir = DataDir::new(data.path());
        init(&dir, Mode::Foreground); // with the coloured console, as `daemun run`
        let hub = livelog::hub();
        let seen = |text: &str| {
            let f = LogFilter {
                text: Some(text.into()),
                ..Default::default()
            };
            hub.since(0, &f, livelog::RING)
        };

        tracing::info!(target: "daemun_server::remote::ftp", share = "nas", "info-before");
        tracing::debug!(target: "daemun_server::remote::ftp", "debug-before");
        assert_eq!(seen("info-before").len(), 1);
        assert_eq!(seen("info-before")[0].fields["share"], "nas");
        assert!(seen("debug-before").is_empty());

        let info = hub.set_level(Some("remote=debug,ftp=trace"), None).unwrap();
        assert_eq!(info.spec, "remote=debug,ftp=trace");
        // A span's fields, formatted first by the coloured console (as in `daemun run`).
        tracing::info_span!("remote", share = "nas").in_scope(|| {
            tracing::debug!(target: "daemun_server::remote::ftp", "debug-after");
        });
        assert_eq!(seen("debug-after").len(), 1);
        // The FTP library logs through `log`, every command it sends included.
        log::trace!(target: "suppaftp::async_ftp::tokio_ftp::control", "CC OUT: PASS hunter2-secret");
        let lines = seen("CC OUT");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].message, "CC OUT: PASS ***");
        assert_eq!(lines[0].target, "suppaftp::async_ftp::tokio_ftp::control");

        hub.set_level(None, None).unwrap();
        tracing::debug!(target: "daemun_server::remote::ftp", "debug-reset");
        assert!(seen("debug-reset").is_empty());
        assert!(hub.set_level(Some("remote=loud"), None).is_err());

        let mut text = String::new();
        for f in std::fs::read_dir(dir.log_dir()).unwrap() {
            let p = f.unwrap().path();
            if p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("daemun.")
            {
                text += &std::fs::read_to_string(p).unwrap();
            }
        }
        assert!(
            text.contains("debug-after") && text.contains("PASS ***"),
            "{text}"
        );
        assert!(!text.contains("hunter2"), "{text}");
        assert!(
            !text.contains('\u{1b}'),
            "no colour codes in the file: {text}"
        );
    }
}
