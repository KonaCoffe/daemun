//! `daemun-agent service ...`: the agent as the Windows service `DaemunAgent`, and the
//! helper that swaps in an update from Daemun (docs/DESIGN.md §18.7, §22).
//!
//! Modeled on `daemun service`: LocalSystem, start on boot, restart on failure, data folder
//! open to SYSTEM and Administrators only.

use clap::Subcommand;

use crate::config::AgentDir;

#[derive(Subcommand)]
pub enum Cmd {
    /// Register the DaemunAgent service as LocalSystem (starts on boot); enroll first
    Install,
    /// Stop and remove the service; settings and keys are kept
    Uninstall,
    Start,
    Stop,
    Status,
    /// Entry point the service manager starts
    #[command(hide = true)]
    Run,
    /// The detached helper an update from Daemun starts
    #[command(hide = true)]
    UpdateApply {
        id: String,
    },
}

/// Whether `cmd` runs under the service manager, where there is no console to log to.
pub fn logs_to_file(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::Run)
}

#[cfg(windows)]
pub fn run(dir: &AgentDir, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Install => win::install(dir),
        Cmd::Uninstall => win::uninstall(),
        Cmd::Start => win::start(),
        Cmd::Stop => win::stop(),
        Cmd::Status => win::status(),
        Cmd::Run => win::run_service(dir.clone()),
        Cmd::UpdateApply { id } => win::update_apply(dir, &id),
    }
}

#[cfg(not(windows))]
pub fn run(_dir: &AgentDir, _cmd: Cmd) -> anyhow::Result<()> {
    anyhow::bail!(
        "`daemun-agent service` manages the Windows service. On Linux and macOS run \
         `daemun-agent run` under systemd or launchd (packaging/linux/daemun-agent.service)"
    )
}

#[cfg(windows)]
pub(crate) mod win {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use anyhow::{Context, anyhow, bail};
    use daemun_core::acl;
    use daemun_core::agents::UpdateStarted;
    use daemun_core::update::check::{self, Options};
    use daemun_core::update::swap::{Engine, InstallDir, ServiceControl as Control};
    use daemun_core::update::{AGENT, Kind, Phase, UpdateState, Version, now_unix, stamp};
    use windows_service::service::{
        Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl,
        ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceFailureActions,
        ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{
        self, ServiceControlHandlerResult, ServiceStatusHandle,
    };
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};

    use crate::config::{AgentConfig, AgentDir};
    use crate::update::{Staged, Updater};
    use crate::{Agent, TunnelState};

    const NAME: &str = AGENT.service;
    const DISPLAY_NAME: &str = "Daemun Agent";
    const DESCRIPTION: &str =
        "Lets a Daemun server reach this server's folders and shell over one outgoing connection.";

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SERVICE_DOES_NOT_EXIST: i32 = 1060;
    const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

    pub const NEEDS_ADMIN: &str =
        "this needs administrator rights: run it from an elevated (Run as administrator) terminal";

    /// How long a started version has to bring its tunnel up before it is rolled back.
    const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
    const START_TIMEOUT: Duration = Duration::from_secs(30);

    static START: OnceLock<AgentDir> = OnceLock::new();

    define_windows_service!(ffi_service_main, service_main);

    fn win32_code(e: &windows_service::Error) -> Option<i32> {
        match e {
            windows_service::Error::Winapi(io) => io.raw_os_error(),
            _ => None,
        }
    }

    // ---- running under the SCM ----

    pub fn run_service(dir: AgentDir) -> anyhow::Result<()> {
        START
            .set(dir)
            .map_err(|_| anyhow!("service started twice"))?;
        service_dispatcher::start(NAME, ffi_service_main).map_err(|e| {
            if win32_code(&e) == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) {
                anyhow!(
                    "`daemun-agent service run` is started by the Windows service manager; \
                     to run in this console use `daemun-agent run`"
                )
            } else {
                e.into()
            }
        })
    }

    fn service_main(_args: Vec<OsString>) {
        if let Err(e) = run_under_scm() {
            tracing::error!("the agent stopped because of an error: {e:#}");
        }
    }

    struct Scm {
        handle: ServiceStatusHandle,
        checkpoint: AtomicU32,
    }

    impl Scm {
        fn set(&self, state: ServiceState, exit: ServiceExitCode, wait: Duration) {
            let pending = matches!(
                state,
                ServiceState::StartPending | ServiceState::StopPending
            );
            let status = ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: state,
                controls_accepted: if state == ServiceState::Running {
                    ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
                } else {
                    ServiceControlAccept::empty()
                },
                exit_code: exit,
                checkpoint: if pending {
                    self.checkpoint.fetch_add(1, Ordering::SeqCst) + 1
                } else {
                    0
                },
                wait_hint: wait,
                process_id: None,
            };
            if let Err(e) = self.handle.set_service_status(status) {
                tracing::warn!(error = %e, "SetServiceStatus failed");
            }
        }
    }

    fn run_under_scm() -> anyhow::Result<()> {
        let dir = START.get().cloned().context("no start options")?;
        let stop = Arc::new(tokio::sync::Notify::new());
        let on_stop = stop.clone();
        let handle = service_control_handler::register(NAME, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                on_stop.notify_one();
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })?;
        let scm = Scm {
            handle,
            checkpoint: AtomicU32::new(0),
        };
        scm.set(
            ServiceState::StartPending,
            ServiceExitCode::NO_ERROR,
            Duration::from_secs(30),
        );
        tracing::info!(data_dir = %dir.path().display(), version = env!("CARGO_PKG_VERSION"), "starting as a Windows service");
        match daemun_core::privileges::drop_unused() {
            Ok(removed) => tracing::debug!(?removed, "privileges the service does not use"),
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "keeping unused privileges"),
        }
        let res = (|| -> anyhow::Result<()> {
            // Locked at enroll and install, so normally only checked; refusing beats using
            // keys that others could read or have placed.
            acl::secure_data_dir(dir.path())?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            let agent = Agent::load(dir.clone())?;
            scm.set(
                ServiceState::Running,
                ServiceExitCode::NO_ERROR,
                Duration::ZERO,
            );
            rt.block_on(agent.run(async { stop.notified().await }));
            scm.set(
                ServiceState::StopPending,
                ServiceExitCode::NO_ERROR,
                Duration::from_secs(10),
            );
            rt.shutdown_timeout(Duration::from_secs(5));
            Ok(())
        })();
        let exit = match &res {
            Ok(()) => ServiceExitCode::NO_ERROR,
            Err(_) => ServiceExitCode::ServiceSpecific(1),
        };
        scm.set(ServiceState::Stopped, exit, Duration::ZERO);
        res
    }

    // ---- install / uninstall / control ----

    fn manager(access: ServiceManagerAccess) -> anyhow::Result<ServiceManager> {
        ServiceManager::local_computer(None::<&str>, access).map_err(|e| match win32_code(&e) {
            Some(ERROR_ACCESS_DENIED) => anyhow!(NEEDS_ADMIN),
            _ => e.into(),
        })
    }

    fn open(access: ServiceAccess) -> anyhow::Result<Service> {
        manager(ServiceManagerAccess::CONNECT)?
            .open_service(NAME, access)
            .map_err(|e| match win32_code(&e) {
                Some(ERROR_SERVICE_DOES_NOT_EXIST) => anyhow!(
                    "the {NAME} service is not installed; run `daemun-agent service install`"
                ),
                Some(ERROR_ACCESS_DENIED) => anyhow!(NEEDS_ADMIN),
                _ => e.into(),
            })
    }

    /// `C:\x` rather than `\\?\C:\x`.
    fn plain(p: PathBuf) -> PathBuf {
        PathBuf::from(p.display().to_string().trim_start_matches(r"\\?\"))
    }

    fn refuse_if_changeable(p: &Path) -> anyhow::Result<()> {
        if let Some(why) = acl::changeable_by_others(p)? {
            bail!(
                "{} cannot hold the binary of a service: {why}. Copy daemun-agent.exe to a \
                 folder only administrators can change, such as C:\\Program Files\\DaemunAgent, \
                 and install from there",
                p.display()
            );
        }
        Ok(())
    }

    pub fn install(dir: &AgentDir) -> anyhow::Result<()> {
        if !acl::is_elevated()? {
            bail!(NEEDS_ADMIN);
        }
        AgentConfig::load(dir).context("enroll this agent first (daemun-agent enroll <token>)")?;
        let exe = plain(std::env::current_exe()?.canonicalize()?);
        refuse_if_changeable(exe.parent().context("the binary has no folder")?)?;
        refuse_if_changeable(&exe)?;
        let data = plain(std::path::absolute(dir.path())?);
        let mgr = manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
        if mgr.open_service(NAME, ServiceAccess::QUERY_STATUS).is_ok() {
            bail!("the {NAME} service already exists; run `daemun-agent service uninstall` first");
        }
        let info = ServiceInfo {
            name: NAME.into(),
            display_name: DISPLAY_NAME.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe.clone(),
            launch_arguments: vec![
                "service".into(),
                "run".into(),
                "--data-dir".into(),
                data.clone().into(),
            ],
            dependencies: vec![],
            account_name: None,
            account_password: None,
        };
        let svc = mgr.create_service(
            &info,
            ServiceAccess::CHANGE_CONFIG
                | ServiceAccess::START
                | ServiceAccess::DELETE
                | ServiceAccess::QUERY_STATUS,
        )?;
        if let Err(e) = finish_install(&svc, &data) {
            let _ = svc.delete();
            return Err(e.context("the service was not installed"));
        }
        println!(
            "installed service {NAME} ({}) running as LocalSystem",
            exe.display()
        );
        println!("start it with: daemun-agent service start");
        Ok(())
    }

    fn finish_install(svc: &Service, data: &Path) -> anyhow::Result<()> {
        svc.set_description(DESCRIPTION)?;
        let restart = |secs| ServiceAction {
            action_type: ServiceActionType::Restart,
            delay: Duration::from_secs(secs),
        };
        svc.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart(5), restart(5), restart(60)]),
        })?;
        svc.set_failure_actions_on_non_crash_failures(true)?;
        acl::restrict_data_dir(data)?;
        if let Some((path, owner)) = acl::foreign_owned(data)? {
            bail!(
                "{} is owned by {owner}, not an administrator, so the service will not trust \
                 it. Remove it, or make Administrators its owner \
                 (icacls \"{}\" /setowner *S-1-5-32-544 /T), then install again",
                path.display(),
                data.display()
            );
        }
        Ok(())
    }

    pub fn uninstall() -> anyhow::Result<()> {
        let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE)?;
        stop_and_wait(&svc)?;
        svc.delete()?;
        println!("removed service {NAME}; settings and keys were kept");
        Ok(())
    }

    fn stop_and_wait(svc: &Service) -> anyhow::Result<()> {
        if svc.query_status()?.current_state != ServiceState::Stopped {
            svc.stop()?;
            wait_for(svc, ServiceState::Stopped, Duration::from_secs(60))?;
        }
        Ok(())
    }

    fn wait_for(svc: &Service, want: ServiceState, timeout: Duration) -> anyhow::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let state = svc.query_status()?.current_state;
            if state == want {
                return Ok(());
            }
            if want == ServiceState::Running && state == ServiceState::Stopped {
                bail!("the service stopped right after starting; see logs\\agent.log");
            }
            if Instant::now() > deadline {
                bail!("timed out waiting for the service to be {want:?} (it is {state:?})");
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn start_within(timeout: Duration) -> anyhow::Result<()> {
        let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::START)?;
        if svc.query_status()?.current_state != ServiceState::Running {
            svc.start::<&str>(&[])?;
            wait_for(&svc, ServiceState::Running, timeout)?;
        }
        Ok(())
    }

    pub fn start() -> anyhow::Result<()> {
        start_within(START_TIMEOUT)?;
        println!("{NAME} is running");
        Ok(())
    }

    pub fn stop() -> anyhow::Result<()> {
        stop_and_wait(&open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP)?)?;
        println!("{NAME} is stopped");
        Ok(())
    }

    pub fn status() -> anyhow::Result<()> {
        let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG)?;
        println!("service:  {NAME} ({DISPLAY_NAME})");
        println!("state:    {:?}", svc.query_status()?.current_state);
        println!(
            "command:  {}",
            svc.query_config()?.executable_path.display()
        );
        Ok(())
    }

    // ---- update ----

    /// Starts `exe args` with no console and `log` as its output, outside any job, so it
    /// outlives the service it is about to stop.
    fn spawn_detached(
        exe: &Path,
        args: &[&std::ffi::OsStr],
        log: std::fs::File,
    ) -> anyhow::Result<std::process::Child> {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        Ok(std::process::Command::new(exe)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()?)
    }

    fn state_path(dir: &AgentDir) -> PathBuf {
        dir.update_dir().join("state.json")
    }

    fn log_path(dir: &AgentDir) -> PathBuf {
        dir.log_dir().join("update.log")
    }

    /// The installed service's exe: the update replaces that file, so it must be this one.
    fn service_exe() -> anyhow::Result<PathBuf> {
        let svc = open(ServiceAccess::QUERY_CONFIG)?;
        let line = svc.query_config()?.executable_path.display().to_string();
        let exe = match line.strip_prefix('"') {
            Some(rest) => rest.split('"').next().unwrap_or_default().to_string(),
            None => line.split(' ').next().unwrap_or_default().to_string(),
        };
        Ok(PathBuf::from(exe))
    }

    /// The agent's side of `daemun agent update`: run by the service, as LocalSystem.
    pub struct ServiceUpdater;

    impl Updater for ServiceUpdater {
        fn start(&self, dir: &AgentDir, staged: &Staged) -> anyhow::Result<UpdateStarted> {
            let exe = plain(std::env::current_exe()?.canonicalize()?);
            let installed = service_exe()?;
            if !installed
                .to_string_lossy()
                .eq_ignore_ascii_case(&exe.to_string_lossy())
            {
                bail!(
                    "this agent does not run as the installed {NAME} service ({}), so it \
                     cannot update itself",
                    installed.display()
                );
            }
            if !exe
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("daemun-agent.exe"))
            {
                bail!("self-update expects the service's exe to be named daemun-agent.exe");
            }
            let install = InstallDir(
                exe.parent().context("the exe has no folder")?.to_path_buf(),
                AGENT,
            );
            refuse_if_changeable(&install.0)?;
            refuse_if_changeable(&install.exe())?;
            let path = state_path(dir);
            if let Some(s) = UpdateState::load(&path)?
                && !s.phase.is_finished()
                && now_unix().saturating_sub(s.started_unix) < 600
            {
                bail!("update {} is still running ({:?})", s.id, s.phase);
            }
            for stale in [install.new_exe(), install.failed_exe()] {
                let _ = std::fs::remove_file(stale);
            }
            std::fs::copy(&staged.path, install.new_exe())
                .with_context(|| format!("cannot copy to {}", install.new_exe().display()))?;
            let current = Version::current();
            let opts = Options {
                sha256: Some(staged.sha256.clone()),
                allow_downgrade: staged.allow_downgrade,
            };
            let cand = match check::check(&install.new_exe(), AGENT, &current, &opts) {
                Ok(c) => c,
                Err(e) => {
                    let _ = std::fs::remove_file(install.new_exe());
                    return Err(e);
                }
            };
            let started = now_unix();
            let id = stamp(started);
            let backup_dir = dir.path().join("backup").join(&id);
            std::fs::create_dir_all(&backup_dir)?;
            let _ = std::fs::copy(dir.config_file(), backup_dir.join("agent.toml"));
            let state = UpdateState {
                id: id.clone(),
                kind: Kind::Update,
                from: current.to_string(),
                to: cand.version.to_string(),
                sha256: cand.sha256,
                install_dir: install.0.clone(),
                backup_dir,
                phase: Phase::Prepared,
                error: None,
                started_unix: started,
                finished_unix: None,
                reported: false,
            };
            state.save(&path)?;
            std::fs::create_dir_all(dir.log_dir())?;
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path(dir))?;
            let data = dir.path().as_os_str().to_owned();
            if let Err(e) = spawn_detached(
                &install.exe(),
                &[
                    "service".as_ref(),
                    "update-apply".as_ref(),
                    id.as_ref(),
                    "--data-dir".as_ref(),
                    &data,
                ],
                log,
            ) {
                let _ = std::fs::remove_file(install.new_exe());
                let _ = std::fs::remove_file(&path);
                return Err(e.context("cannot start the update helper"));
            }
            Ok(UpdateStarted {
                from: state.from,
                to: state.to,
            })
        }
    }

    /// The detached helper: swap, restart, wait for the tunnel, roll back if it fails.
    pub fn update_apply(dir: &AgentDir, id: &str) -> anyhow::Result<()> {
        // Let the service send Daemun its answer before it is stopped.
        std::thread::sleep(Duration::from_secs(2));
        let path = state_path(dir);
        let mut state = UpdateState::load(&path)?.context("no update is prepared")?;
        if state.id != id || state.phase != Phase::Prepared {
            bail!(
                "update {id} is not the prepared one ({} is {:?})",
                state.id,
                state.phase
            );
        }
        let mut svc = AgentService {
            dir: dir.clone(),
            started_unix: 0,
        };
        let mut out = std::io::stdout();
        let phase = Engine {
            program: AGENT,
            state: &mut state,
            state_path: &path,
            data_dir: dir.path(),
            svc: &mut svc,
            log: &mut out,
        }
        .run();
        match phase {
            Phase::Verified => Ok(()),
            _ => bail!("update {id} ended {phase:?}"),
        }
    }

    struct AgentService {
        dir: AgentDir,
        /// When the version being checked was started.
        started_unix: u64,
    }

    impl Control for AgentService {
        fn stop(&mut self) -> anyhow::Result<()> {
            stop_and_wait(&open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP)?)
        }

        fn start(&mut self) -> anyhow::Result<()> {
            self.started_unix = now_unix();
            start_within(START_TIMEOUT)
        }

        /// The tunnel came up again, from `version`, after this start.
        fn probe(&mut self, version: &str) -> anyhow::Result<()> {
            let deadline = Instant::now() + PROBE_TIMEOUT;
            let mut last = String::from("the tunnel has not come up");
            while Instant::now() < deadline {
                if let Some(t) = std::fs::read(self.dir.tunnel_file())
                    .ok()
                    .and_then(|b| serde_json::from_slice::<TunnelState>(&b).ok())
                {
                    if t.version == version && t.since_unix >= self.started_unix {
                        return Ok(());
                    }
                    last = format!(
                        "the last tunnel was version {} at {}",
                        t.version,
                        stamp(t.since_unix)
                    );
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            bail!(
                "no tunnel from {version} within {}s ({last})",
                PROBE_TIMEOUT.as_secs()
            )
        }
    }
}
