//! `daemun service update` (docs/DESIGN.md §22): check a new build, copy it next to the
//! installed exe, back up the settings, and hand over to a detached helper that swaps,
//! restarts, verifies and rolls back.

#[cfg_attr(not(windows), allow(unused_imports))]
pub use daemun_core::update::{check, swap};

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::Args;
use daemun_core::config::DataDir;
use daemun_core::update::{CONFIG_FILES, UpdateState};

#[derive(Args)]
pub struct UpdateArgs {
    /// The new daemun.exe, for example one uploaded over SFTP (a real Windows path)
    #[arg(required_unless_present_any = ["rollback", "status"])]
    pub exe: Option<PathBuf>,
    /// The SHA-256 the release publishes for this exe (64 hex digits); required with <EXE>,
    /// and the file is refused unless it matches
    #[arg(long, conflicts_with_all = ["rollback", "status"])]
    pub sha256: Option<String>,
    /// Install a version that is not newer than the installed one
    #[arg(long, conflicts_with_all = ["rollback", "status"])]
    pub allow_downgrade: bool,
    /// Go back to the version before the last update (daemun.old.exe)
    #[arg(long, conflicts_with_all = ["exe", "status"])]
    pub rollback: bool,
    /// Show the last update and the end of logs\update.log
    #[arg(long, conflicts_with = "exe")]
    pub status: bool,
}

pub fn run(dir: &DataDir, args: UpdateArgs) -> anyhow::Result<()> {
    if args.status {
        return show_status(&service_data_dir(dir)?);
    }
    // The new exe runs as LocalSystem; a file swapped on its way to the server must not.
    if args.exe.is_some() && args.sha256.is_none() {
        bail!(
            "pass the release's SHA-256 with --sha256 <64 hex digits>: the value for this exe \
             in daemun-<version>-<arch>-windows.sha256 on the release page. The file is \
             installed only if it matches"
        );
    }
    imp::start(dir, args)
}

/// The hidden `service update-apply <id>`, run by the detached helper.
pub fn apply(dir: &DataDir, id: &str) -> anyhow::Result<()> {
    imp::apply(dir, id)
}

/// The data folder the installed service uses: its `--data-dir`, which may differ from
/// this command's when it was started from a session with another environment.
fn service_data_dir(dir: &DataDir) -> anyhow::Result<DataDir> {
    Ok(imp::installed()
        .ok()
        .and_then(|i| i.data_dir)
        .map(DataDir::new)
        .unwrap_or_else(|| dir.clone()))
}

fn show_status(dir: &DataDir) -> anyhow::Result<()> {
    match UpdateState::load(&UpdateState::path(dir))? {
        None => println!("no update has been run"),
        Some(s) => {
            println!("{}", s.summary());
            println!("  id        {}", s.id);
            println!("  phase     {:?}", s.phase);
            println!("  sha256    {}", s.sha256);
            println!("  backup    {}", s.backup_dir.display());
            println!("  audited   {}", if s.reported { "yes" } else { "not yet" });
        }
    }
    let log = log_path(dir);
    if let Ok(tail) = tail(&log, 4096) {
        println!("\n{}:", log.display());
        print!("{tail}");
    }
    Ok(())
}

fn log_path(dir: &DataDir) -> PathBuf {
    dir.log_dir().join("update.log")
}

/// The last `max` bytes of a file, starting at a whole line.
fn tail(path: &Path, max: u64) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(max)))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    Ok(match (len > max, text.find('\n')) {
        (true, Some(i)) => text[i + 1..].to_string(),
        _ => text.into_owned(),
    })
}

/// Copies the settings files that exist into `backup\<id>\`.
fn backup_configs(data: &Path, backup: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(backup)
        .with_context(|| format!("cannot create {}", backup.display()))?;
    for name in CONFIG_FILES {
        let from = data.join(name);
        if from.is_file() {
            std::fs::copy(&from, backup.join(name))
                .with_context(|| format!("cannot back up {}", from.display()))?;
        }
    }
    Ok(())
}

/// The service's command line, split as Windows does (`CommandLineToArgvW` rules).
fn split_command_line(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut n = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    n += 1;
                }
                if chars.peek() == Some(&'"') {
                    cur.extend(std::iter::repeat_n('\\', n / 2));
                    if n % 2 == 1 {
                        chars.next();
                        cur.push('"');
                    }
                } else {
                    cur.extend(std::iter::repeat_n('\\', n));
                }
                in_arg = true;
            }
            '"' => {
                quoted = !quoted;
                in_arg = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_arg {
                    out.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            c => {
                cur.push(c);
                in_arg = true;
            }
        }
    }
    if in_arg {
        out.push(cur);
    }
    out
}

/// The installed service: its exe and `--data-dir`.
#[derive(Debug, PartialEq)]
struct Installed {
    exe: PathBuf,
    data_dir: Option<PathBuf>,
}

fn parse_installed(command_line: &str) -> anyhow::Result<Installed> {
    let args = split_command_line(command_line);
    let exe = args.first().context("the service has no command line")?;
    let data_dir = args
        .windows(2)
        .find_map(|w| (w[0] == "--data-dir").then(|| PathBuf::from(&w[1])));
    let data_dir = data_dir.or_else(|| {
        args.iter()
            .find_map(|a| a.strip_prefix("--data-dir=").map(PathBuf::from))
    });
    Ok(Installed {
        exe: PathBuf::from(exe),
        data_dir,
    })
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn start(_dir: &DataDir, _args: UpdateArgs) -> anyhow::Result<()> {
        bail!("self-update works on the installed Windows service only")
    }

    pub fn apply(_dir: &DataDir, _id: &str) -> anyhow::Result<()> {
        bail!("self-update works on the installed Windows service only")
    }

    pub fn installed() -> anyhow::Result<Installed> {
        bail!("no Windows service here")
    }
}

#[cfg(windows)]
mod imp {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};

    use daemun_core::acl;
    use daemun_core::config::Config;
    use daemun_core::ipc::{Request, Response};
    use daemun_core::update::{DAEMUN, Kind, Phase, Version, now_unix, stamp};

    use super::check::{self, Candidate};
    use super::swap::{Engine, InstallDir, ServiceControl};
    use super::*;
    use crate::service::win as svc;

    pub fn installed() -> anyhow::Result<Installed> {
        parse_installed(&svc::command_line()?)
    }

    pub fn start(dir: &DataDir, args: UpdateArgs) -> anyhow::Result<()> {
        if !acl::is_elevated()? {
            bail!(svc::NEEDS_ADMIN);
        }
        let inst = installed()?;
        let data = inst
            .data_dir
            .clone()
            .map(DataDir::new)
            .unwrap_or_else(|| dir.clone());
        let install = InstallDir(
            inst.exe
                .parent()
                .context("the service's exe has no folder")?
                .to_path_buf(),
            DAEMUN,
        );
        if !inst
            .exe
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("daemun.exe"))
        {
            bail!(
                "the service runs {}; self-update expects it to be named daemun.exe",
                inst.exe.display()
            );
        }
        let _lock = Lock::take(data.path())?;
        // The install checks again: a folder that became writable by others must not
        // receive an exe that will run as LocalSystem.
        svc::refuse_if_changeable(&install.0)?;
        svc::refuse_if_changeable(&install.exe())?;
        let current = check::parse_version_output(&check::run_version(&install.exe())?, DAEMUN)
            .context("reading the installed version")?;
        for stale in [install.new_exe(), install.failed_exe()] {
            remove_if_exists(&stale)?;
        }

        let (kind, cand) = if args.rollback {
            let old = install.old_exe();
            if !old.is_file() {
                bail!(
                    "there is no previous version to go back to ({} is missing)",
                    old.display()
                );
            }
            let cand = check::check(
                &old,
                DAEMUN,
                &current,
                &check::Options {
                    sha256: None,
                    allow_downgrade: true,
                },
            )
            .context("the previous version does not pass the checks")?;
            std::fs::rename(&old, install.new_exe())
                .with_context(|| format!("cannot rename {}", old.display()))?;
            (Kind::Rollback, cand)
        } else {
            let src = args.exe.expect("clap requires the exe");
            std::fs::copy(&src, install.new_exe()).with_context(|| {
                format!(
                    "cannot copy {} to {}",
                    src.display(),
                    install.new_exe().display()
                )
            })?;
            let opts = check::Options {
                sha256: args.sha256,
                allow_downgrade: args.allow_downgrade,
            };
            match check::check(&install.new_exe(), DAEMUN, &current, &opts) {
                // daemun.old.exe stays until the swap replaces it, so a failure before
                // then keeps `--rollback` working.
                Ok(c) => (Kind::Update, c),
                Err(e) => {
                    let _ = std::fs::remove_file(install.new_exe());
                    return Err(e.context(format!("{} was not installed", src.display())));
                }
            }
        };
        let new_exe = install.new_exe();
        let old_exe = install.old_exe();
        let res = hand_over(&data, install, kind, &current, cand, _lock);
        if res.is_err() {
            // Nothing was handed over: put the candidate back where it came from.
            let _ = match kind {
                Kind::Rollback => std::fs::rename(&new_exe, &old_exe),
                Kind::Update => std::fs::remove_file(&new_exe),
            };
        }
        res
    }

    fn hand_over(
        data: &DataDir,
        install: InstallDir,
        kind: Kind,
        current: &Version,
        cand: Candidate,
        mut lock: Lock,
    ) -> anyhow::Result<()> {
        let started = now_unix();
        let id = stamp(started);
        let backup_dir = data.path().join("backup").join(&id);
        backup_configs(data.path(), &backup_dir)?;
        let state = UpdateState {
            id: id.clone(),
            kind,
            from: current.to_string(),
            to: cand.version.to_string(),
            sha256: cand.sha256.clone(),
            install_dir: install.0.clone(),
            backup_dir,
            phase: Phase::Prepared,
            error: None,
            started_unix: started,
            finished_unix: None,
            reported: false,
        };
        state.save(&UpdateState::path(data))?;

        let begin = Request::UpdateBegin {
            kind,
            from: state.from.clone(),
            to: state.to.clone(),
            sha256: state.sha256.clone(),
            user: std::env::var("DAEMUN_SSH_USER").ok(),
        };
        match crate::ctl::call_ok(begin) {
            Ok(Some(_)) => {}
            Ok(None) => println!(
                "note: the service is not running, so update-start is not in the audit log"
            ),
            Err(e) => println!("note: update-start is not in the audit log: {e:#}"),
        }

        let log = log_path(data);
        std::fs::create_dir_all(data.log_dir())?;
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .with_context(|| format!("cannot write {}", log.display()))?;
        let data_arg = data.path().as_os_str().to_owned();
        let child = svc::spawn_detached(
            &install.exe(),
            &[
                "service".as_ref(),
                "update-apply".as_ref(),
                id.as_ref(),
                "--data-dir".as_ref(),
                &data_arg,
            ],
            log_file,
        )
        .context("cannot start the update helper")?;
        lock.hand_to(child.id())?;
        println!(
            "{} {} -> {} (sha256 {})",
            match kind {
                Kind::Update => "updating",
                Kind::Rollback => "rolling back",
            },
            state.from,
            state.to,
            state.sha256
        );
        println!(
            "the service restarts now and this session will be disconnected; if {} does not \
             come up within 30s the previous version is put back.",
            state.to
        );
        println!(
            "afterwards: daemun service update --status (log in {})",
            log.display()
        );
        Ok(())
    }

    pub fn apply(dir: &DataDir, id: &str) -> anyhow::Result<()> {
        let path = UpdateState::path(dir);
        let mut state = UpdateState::load(&path)?.context("no update is prepared")?;
        if state.id != id || state.phase != Phase::Prepared {
            bail!(
                "update {id} is not the prepared one ({} is {:?})",
                state.id,
                state.phase
            );
        }
        let mut service = WinService::new(dir)?;
        let mut out = std::io::stdout();
        let phase = Engine {
            program: DAEMUN,
            state: &mut state,
            state_path: &path,
            data_dir: dir.path(),
            svc: &mut service,
            log: &mut out,
        }
        .run();
        // The service audits the outcome; if it cannot be reached it does so at its next start.
        if let Err(e) = crate::ctl::call_ok(Request::UpdateReport) {
            println!(
                "{} could not report to the service: {e:#}",
                stamp(now_unix())
            );
        }
        Lock::release(dir.path());
        match phase {
            Phase::Verified => Ok(()),
            _ => bail!("update {id} ended {phase:?}"),
        }
    }

    struct WinService {
        data: DataDir,
    }

    impl WinService {
        fn new(dir: &DataDir) -> anyhow::Result<Self> {
            Ok(Self { data: dir.clone() })
        }
    }

    const START_TIMEOUT: Duration = Duration::from_secs(30);

    impl ServiceControl for WinService {
        fn stop(&mut self) -> anyhow::Result<()> {
            svc::stop_quietly()
        }

        fn start(&mut self) -> anyhow::Result<()> {
            svc::start_within(START_TIMEOUT)
        }

        /// Within 30 s: the SSH port sends an `SSH-2.0-` banner and `status` over the
        /// control pipe reports `version`.
        fn probe(&mut self, version: &str) -> anyhow::Result<()> {
            let deadline = Instant::now() + START_TIMEOUT;
            let mut last = anyhow::anyhow!("not checked");
            while Instant::now() < deadline {
                match self.probe_once(version) {
                    Ok(()) => return Ok(()),
                    Err(e) => last = e,
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(last.context(format!("not ready within {}s", START_TIMEOUT.as_secs())))
        }
    }

    impl WinService {
        fn probe_once(&self, version: &str) -> anyhow::Result<()> {
            let cfg = Config::load_or_init(&self.data)?;
            let host = match cfg.server.listen_addr.as_str() {
                "0.0.0.0" | "" => "127.0.0.1",
                "::" | "[::]" => "::1",
                other => other,
            };
            let addr = (host, cfg.server.port)
                .to_socket_addrs()?
                .next()
                .context("no address to check")?;
            let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
                .with_context(|| format!("SSH port {addr} does not answer"))?;
            tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut banner = String::new();
            BufReader::new(tcp.take(256)).read_line(&mut banner)?;
            if !banner.starts_with("SSH-2.0-") {
                bail!(
                    "SSH port {addr} answered {:?}, not an SSH banner",
                    banner.trim()
                );
            }
            match crate::ctl::call_ok(Request::Status)? {
                Some(Response::Status(s)) if s.version == version => Ok(()),
                Some(Response::Status(s)) => {
                    bail!("the service reports version {}, not {version}", s.version)
                }
                _ => bail!("the control pipe does not answer"),
            }
        }
    }

    fn remove_if_exists(p: &Path) -> anyhow::Result<()> {
        match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("cannot remove {}", p.display()))
            }
            _ => Ok(()),
        }
    }

    /// `update.lock` in the data folder, holding the PID of whoever runs the update. A
    /// lock whose process is gone is stale and taken over.
    struct Lock {
        path: PathBuf,
        /// False once the helper owns it; the helper removes it when done.
        owned: bool,
    }

    impl Lock {
        fn take(data: &Path) -> anyhow::Result<Self> {
            let path = data.join("update.lock");
            for _ in 0..2 {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(mut f) => {
                        write!(f, "{}", std::process::id())?;
                        return Ok(Self { path, owned: true });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        let pid = std::fs::read_to_string(&path)
                            .ok()
                            .and_then(|s| s.trim().parse::<u32>().ok());
                        if let Some(pid) = pid.filter(|p| svc::pid_alive(*p)) {
                            bail!(
                                "another update is running (process {pid}); see `daemun service update --status`"
                            );
                        }
                        let _ = std::fs::remove_file(&path);
                    }
                    Err(e) => {
                        return Err(e).with_context(|| format!("cannot create {}", path.display()));
                    }
                }
            }
            bail!("cannot take {}", path.display())
        }

        fn hand_to(&mut self, pid: u32) -> anyhow::Result<()> {
            std::fs::write(&self.path, pid.to_string())?;
            self.owned = false;
            Ok(())
        }

        fn release(data: &Path) {
            let _ = std::fs::remove_file(data.join("update.lock"));
        }
    }

    impl Drop for Lock {
        fn drop(&mut self) {
            if self.owned {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_service_command_lines() {
        assert_eq!(
            split_command_line(
                r#""C:\Program Files\Daemun\daemun.exe" service run --data-dir "C:\ProgramData\Daemun""#
            ),
            [
                r"C:\Program Files\Daemun\daemun.exe",
                "service",
                "run",
                "--data-dir",
                r"C:\ProgramData\Daemun"
            ]
        );
        assert_eq!(
            split_command_line(r#"a\\\"b "c d\\" e"#),
            [r#"a\"b"#, r"c d\", "e"]
        );
        assert_eq!(
            split_command_line(r"C:\x\daemun.exe  run "),
            [r"C:\x\daemun.exe", "run"]
        );
        assert_eq!(split_command_line(r#""" x"#), ["", "x"]);
    }

    #[test]
    fn finds_the_services_exe_and_data_folder() {
        let i = parse_installed(
            r#""C:\Program Files\Daemun\daemun.exe" service run --data-dir "D:\Daemun data""#,
        )
        .unwrap();
        assert_eq!(i.exe, PathBuf::from(r"C:\Program Files\Daemun\daemun.exe"));
        assert_eq!(i.data_dir, Some(PathBuf::from(r"D:\Daemun data")));
        let i = parse_installed(r"C:\d\daemun.exe service run").unwrap();
        assert_eq!(i.data_dir, None);
        let i = parse_installed(r"C:\d\daemun.exe service run --data-dir=C:\x").unwrap();
        assert_eq!(i.data_dir, Some(PathBuf::from(r"C:\x")));
    }

    #[test]
    fn backs_up_only_existing_settings() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "a").unwrap();
        std::fs::write(tmp.path().join("users.toml"), "b").unwrap();
        let backup = tmp.path().join("backup").join("1");
        backup_configs(tmp.path(), &backup).unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&backup)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["config.toml", "users.toml"]);
    }

    #[test]
    fn an_exe_without_its_sha256_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let args = UpdateArgs {
            exe: Some(tmp.path().join("daemun.exe")),
            sha256: None,
            allow_downgrade: false,
            rollback: false,
            status: false,
        };
        let err = run(&DataDir::new(tmp.path()), args).unwrap_err();
        assert!(err.to_string().contains("--sha256"), "{err}");
    }

    #[test]
    fn tails_whole_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("log");
        std::fs::write(&f, "first line\nsecond\nthird\n").unwrap();
        assert_eq!(tail(&f, 13).unwrap(), "third\n");
        assert_eq!(tail(&f, 100).unwrap(), "first line\nsecond\nthird\n");
    }
}
