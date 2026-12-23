//! `daemun service ...` and the service entry point (docs/DESIGN.md §6). M2 owns this file.

use clap::Subcommand;
use daemun_core::config::DataDir;

#[derive(Subcommand)]
pub enum Cmd {
    /// Register the Daemun service as LocalSystem (starts on boot) and lock down the data folder
    Install,
    /// Stop and remove the service; config, accounts and logs are kept
    Uninstall,
    Start,
    Stop,
    Restart,
    Status,
    /// Replace the installed daemun.exe with a new build; a build that does not come up
    /// is rolled back automatically
    Update(crate::update::UpdateArgs),
    /// Entry point the service manager starts
    #[command(hide = true)]
    Run,
    /// The detached helper that `update` starts
    #[command(hide = true)]
    UpdateApply {
        id: String,
    },
}

#[cfg(windows)]
pub fn run(dir: &DataDir, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Install => win::install(dir),
        Cmd::Uninstall => win::uninstall(),
        Cmd::Start => win::start(),
        Cmd::Stop => win::stop(),
        Cmd::Restart if std::env::var_os("DAEMUN_SSH_USER").is_some() => win::restart_detached(dir),
        Cmd::Restart => {
            win::stop()?;
            win::start()
        }
        Cmd::Status => win::status(),
        Cmd::Update(args) => crate::update::run(dir, args),
        Cmd::UpdateApply { id } => crate::update::apply(dir, &id),
        Cmd::Run => win::run_service(dir.clone()),
    }
}

#[cfg(not(windows))]
pub fn run(dir: &DataDir, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Update(args) => crate::update::run(dir, args),
        // The .deb and .rpm put the unit here (docs/DESIGN.md §14.3); the package manager
        // owns it, so it is not installed or removed by hand.
        _ if PACKAGED_UNITS
            .iter()
            .any(|u| std::path::Path::new(u).exists()) =>
        {
            anyhow::bail!(
                "Daemun was installed from a package, which runs it as the systemd service \
             {LINUX_UNIT}: use `sudo systemctl start|stop|restart|status {LINUX_UNIT}`, and \
             the package manager to install or remove it"
            )
        }
        _ => anyhow::bail!(
            "`daemun service` manages the Windows service. On Linux and macOS run `daemun run` \
             under systemd or launchd (packaging/linux/daemun.service, \
             packaging/macos/io.github.konacoffe.daemun.plist), install the .deb or .rpm \
             package, or use the Docker image"
        ),
    }
}

/// The Windows service as `service install` registers it. The MSI (`crates/daemun/wix/main.wxs`)
/// registers the same; a test compares them (docs/DESIGN.md §14.3).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SERVICE_NAME: &str = "Daemun";
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SERVICE_DISPLAY_NAME: &str = "Daemun SSH/SFTP Server";
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SERVICE_DESCRIPTION: &str = "Self-hosted SSH/SFTP server with its own accounts.";
/// Recovery: restart after these many seconds on the first, second and later failures; the
/// count starts over after `SERVICE_FAILURE_RESET_SECS`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SERVICE_RESTART_SECS: [u64; 3] = [5, 5, 60];
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const SERVICE_FAILURE_RESET_SECS: u64 = 24 * 3600;

/// The systemd unit of the Linux packages, and where they install it (`/lib` is the same
/// folder on merged-/usr systems, the other where it is not).
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const LINUX_UNIT: &str = "daemun";
#[cfg_attr(windows, allow(dead_code))]
pub(crate) const PACKAGED_UNITS: [&str; 2] = [
    "/usr/lib/systemd/system/daemun.service",
    "/lib/systemd/system/daemun.service",
];

#[cfg(windows)]
pub(crate) mod win {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use anyhow::{Context, anyhow, bail};
    use daemun_core::acl;
    use daemun_core::api::RunMode;
    use daemun_core::config::DataDir;
    use tokio_util::sync::CancellationToken;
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

    use crate::run::{RunOptions, run_blocking};

    use super::{
        SERVICE_DESCRIPTION as DESCRIPTION, SERVICE_DISPLAY_NAME as DISPLAY_NAME,
        SERVICE_FAILURE_RESET_SECS, SERVICE_NAME as NAME, SERVICE_RESTART_SECS,
    };

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SERVICE_DOES_NOT_EXIST: i32 = 1060;
    const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

    /// The SCM calls `service_main` without our command line, so it is kept here.
    static START: OnceLock<DataDir> = OnceLock::new();

    define_windows_service!(ffi_service_main, service_main);

    /// `service restart` typed in a Daemun SSH session. Stopping the service ends the
    /// session and everything started in it, so a detached copy of this command, outside
    /// the session's job, does the restart.
    /// `service restart` typed in a Daemun SSH session. Stopping the service ends the
    /// session and everything started in it, so a detached copy of this command, outside
    /// the session's job, does the restart.
    pub fn restart_detached(dir: &DataDir) -> anyhow::Result<()> {
        // Nobody is left to read its output, so it goes to a file for the next login.
        let logs = dir.log_dir();
        std::fs::create_dir_all(&logs)?;
        let log_path = logs.join("restart.log");
        let log = std::fs::File::create(&log_path)
            .with_context(|| format!("cannot write {}", log_path.display()))?;
        spawn_detached(
            &std::env::current_exe()?,
            &["service".as_ref(), "restart".as_ref()],
            log,
        )
        .context("cannot start the restart")?;
        println!(
            "restarting the service; this session will be disconnected (result in {})",
            log_path.display()
        );
        Ok(())
    }

    /// Starts `exe args` outside this process's job (an SSH session's job ends with the
    /// session), with no console, no inherited handles but `log` as stdout and stderr.
    pub fn spawn_detached(
        exe: &Path,
        args: &[&std::ffi::OsStr],
        log: std::fs::File,
    ) -> anyhow::Result<std::process::Child> {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // The session's pipes are this process's std handles. Inherited by the child,
        // they would keep the session's output open, and the service would wait for it
        // to close while the child waits for the service to stop.
        unsafe {
            use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
            use windows_sys::Win32::System::Console::{
                GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            };
            for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                let h = GetStdHandle(which);
                if !h.is_null() {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
        Ok(std::process::Command::new(exe)
            .args(args)
            .env_remove("DAEMUN_SSH_USER")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()?)
    }

    /// Whether a process with this id is still running.
    pub fn pid_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: the handle is checked and closed; the exit code is written to a local.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            ok && code == STILL_ACTIVE as u32
        }
    }

    /// The installed service's command line: exe and arguments.
    pub fn command_line() -> anyhow::Result<String> {
        let svc = open(ServiceAccess::QUERY_CONFIG)?;
        Ok(svc.query_config()?.executable_path.display().to_string())
    }

    pub fn stop_quietly() -> anyhow::Result<()> {
        stop_and_wait(&open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP)?)
    }

    pub fn start_within(timeout: Duration) -> anyhow::Result<()> {
        let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::START)?;
        if svc.query_status()?.current_state != ServiceState::Running {
            svc.start::<&str>(&[])?;
            wait_for(&svc, ServiceState::Running, timeout)?;
        }
        Ok(())
    }

    fn win32_code(e: &windows_service::Error) -> Option<i32> {
        match e {
            windows_service::Error::Winapi(io) => io.raw_os_error(),
            _ => None,
        }
    }

    pub const NEEDS_ADMIN: &str =
        "this needs administrator rights: run it from an elevated (Run as administrator) terminal";

    // ---- running under the SCM ----

    pub fn run_service(dir: DataDir) -> anyhow::Result<()> {
        START
            .set(dir)
            .map_err(|_| anyhow!("service started twice"))?;
        service_dispatcher::start(NAME, ffi_service_main).map_err(|e| {
            if win32_code(&e) == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) {
                anyhow!(
                    "`daemun service run` is started by the Windows service manager; \
                     to run in this console use `daemun run`"
                )
            } else {
                e.into()
            }
        })
    }

    fn service_main(_args: Vec<OsString>) {
        // No console here: errors go to the log file and the exit code.
        if let Err(e) = run_under_scm() {
            tracing::error!("Daemun stopped because of an error: {e:#}");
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
        crate::logging::init(&dir, crate::logging::Mode::Service);
        let token = CancellationToken::new();
        let stop = token.clone();
        let handle = service_control_handler::register(NAME, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop.cancel();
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
        tracing::info!(data_dir = %dir.path().display(), "starting as a Windows service");
        match daemun_core::privileges::drop_unused() {
            Ok(removed) => tracing::debug!(?removed, "privileges the service does not use"),
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "keeping unused privileges"),
        }

        // Locked at install, so normally only checked; refusing beats serving keys or
        // accounts that others could read or have placed.
        if let Err(e) = acl::secure_data_dir(dir.path()) {
            scm.set(
                ServiceState::Stopped,
                ServiceExitCode::ServiceSpecific(1),
                Duration::ZERO,
            );
            return Err(e);
        }

        let opts = RunOptions {
            port: None,
            run_mode: RunMode::Service,
        };
        // Running only once the port is bound, so a failed start shows as a failure.
        let ready = || {
            scm.set(
                ServiceState::Running,
                ServiceExitCode::NO_ERROR,
                Duration::ZERO,
            )
        };
        let res = run_blocking(dir, opts, ready, async {
            token.cancelled().await;
            scm.set(
                ServiceState::StopPending,
                ServiceExitCode::NO_ERROR,
                Duration::from_secs(30),
            );
        });
        // A service-specific code makes the SCM apply its recovery (restart) actions.
        let exit = match &res {
            Ok(()) => ServiceExitCode::NO_ERROR,
            Err(_) => ServiceExitCode::ServiceSpecific(1),
        };
        if res.is_ok() {
            tracing::info!("Daemun service stopped");
        }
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
                Some(ERROR_SERVICE_DOES_NOT_EXIST) => {
                    anyhow!("the {NAME} service is not installed; run `daemun service install`")
                }
                Some(ERROR_ACCESS_DENIED) => anyhow!(NEEDS_ADMIN),
                _ => e.into(),
            })
    }

    /// `C:\x` rather than `\\?\C:\x`, which the SCM and people read more easily.
    fn plain(p: PathBuf) -> PathBuf {
        PathBuf::from(p.display().to_string().trim_start_matches(r"\\?\"))
    }

    pub fn refuse_if_changeable(p: &Path) -> anyhow::Result<()> {
        if let Some(why) = acl::changeable_by_others(p)? {
            bail!(
                "{} cannot hold the binary of a service: {why}. Copy daemun.exe to a folder \
                 only administrators can change, such as C:\\Program Files\\Daemun, and \
                 install from there",
                p.display()
            );
        }
        Ok(())
    }

    pub fn install(dir: &DataDir) -> anyhow::Result<()> {
        if !acl::is_elevated()? {
            bail!(NEEDS_ADMIN);
        }
        let exe = plain(std::env::current_exe()?.canonicalize()?);
        // The service runs this file with high rights: others must not be able to swap it.
        refuse_if_changeable(exe.parent().context("the binary has no folder")?)?;
        refuse_if_changeable(&exe)?;
        let data = plain(std::path::absolute(dir.path())?);

        let mgr = manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
        if mgr.open_service(NAME, ServiceAccess::QUERY_STATUS).is_ok() {
            bail!(
                "the {NAME} service already exists; run `daemun service uninstall` first to replace it"
            );
        }
        let args: Vec<OsString> = vec![
            "service".into(),
            "run".into(),
            "--data-dir".into(),
            data.clone().into(),
        ];
        let info = ServiceInfo {
            name: NAME.into(),
            display_name: DISPLAY_NAME.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe.clone(),
            launch_arguments: args,
            dependencies: vec![],
            // None = LocalSystem, the only account (docs/DESIGN.md §3).
            account_name: None,
            account_password: None,
        };
        // START too: setting restart-on-failure actions needs SERVICE_START on the handle.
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
        println!(
            "data folder {} is now open to SYSTEM and Administrators only",
            data.display()
        );
        println!("start it with: daemun service start");
        Ok(())
    }

    fn finish_install(svc: &Service, data: &Path) -> anyhow::Result<()> {
        svc.set_description(DESCRIPTION)?;
        let restart = |secs| ServiceAction {
            action_type: ServiceActionType::Restart,
            delay: Duration::from_secs(secs),
        };
        svc.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(
                SERVICE_FAILURE_RESET_SECS,
            )),
            reboot_msg: None,
            command: None,
            actions: Some(SERVICE_RESTART_SECS.map(restart).to_vec()),
        })?;
        svc.set_failure_actions_on_non_crash_failures(true)?;
        acl::restrict_data_dir(data)?;
        // Locked now, so nothing new can appear. A non-admin may have placed accounts or a
        // host key before; the service must not trust them.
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
        println!("removed service {NAME}; config, accounts and logs were kept");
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
                bail!(
                    "the service stopped right after starting; see the log in the data folder's logs\\"
                );
            }
            if Instant::now() > deadline {
                bail!("timed out waiting for the service to be {want:?} (it is {state:?})");
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn start() -> anyhow::Result<()> {
        let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::START)?;
        if svc.query_status()?.current_state != ServiceState::Running {
            svc.start::<&str>(&[])?;
            wait_for(&svc, ServiceState::Running, Duration::from_secs(30))?;
        }
        println!("{NAME} is running");
        Ok(())
    }

    pub fn stop() -> anyhow::Result<()> {
        let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP)?;
        stop_and_wait(&svc)?;
        println!("{NAME} is stopped");
        Ok(())
    }

    pub fn status() -> anyhow::Result<()> {
        let svc = open(ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG)?;
        let status = svc.query_status()?;
        let config = svc.query_config()?;
        println!("service:  {NAME} ({DISPLAY_NAME})");
        println!("state:    {:?}", status.current_state);
        println!("start:    {:?}", config.start_type);
        println!(
            "account:  {}",
            config
                .account_name
                .as_deref()
                .map(|a| a.to_string_lossy().into_owned())
                .unwrap_or_else(|| "LocalSystem".into())
        );
        println!("command:  {}", config.executable_path.display());
        Ok(())
    }
}
