//! What is on this computer, the Windows Installer run, and the first administrator.

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use daemun_core::admins::AdminDb;
use daemun_core::config::{Config, DataDir};
use windows_sys::Win32::System::ApplicationInstallationAndServicing as msi;
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};

const MSI: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/daemun.msi"));
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The service the MSI registers (crates/daemun/wix/main.wxs).
const SERVICE: &str = "Daemun";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// Not installed, but a data folder with a config.toml is left from before.
    Data,
    /// The service exists, registered by `daemun service install` from somewhere else.
    Manual,
    Older,
    Same,
    Newer(String),
}

fn env_dir(name: &str, fallback: &str) -> PathBuf {
    std::env::var_os(name).map_or_else(|| fallback.into(), PathBuf::from)
}

/// `%ProgramData%\Daemun`: the MSI's service and the CLI use the default folder.
pub fn data_dir() -> DataDir {
    DataDir::system_default()
}

pub fn program_dir() -> PathBuf {
    env_dir("ProgramW6432", r"C:\Program Files").join("Daemun")
}

pub fn daemun_exe() -> PathBuf {
    program_dir().join("daemun.exe")
}

/// The config.toml there, if any; `Err` when it is there but cannot be read.
pub fn current_config() -> Result<Option<Config>, String> {
    let dir = data_dir();
    if !dir.config_file().exists() {
        return Ok(None);
    }
    Config::load(&dir).map(Some).map_err(|e| format!("{e:#}"))
}

/// Names of the web console administrators already there.
pub fn admins() -> Vec<String> {
    AdminDb::load(&data_dir().admins_file())
        .map(|db| db.admins().iter().map(|a| a.name.clone()).collect())
        .unwrap_or_default()
}

fn triple(v: &str) -> Vec<u64> {
    v.split(['.', '-'])
        .take(3)
        .filter_map(|n| n.parse().ok())
        .collect()
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn sc(args: &[&str]) -> Option<String> {
    let sc = env_dir("SystemRoot", r"C:\Windows").join(r"System32\sc.exe");
    let out = Command::new(sc)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn found() -> Found {
    let exe = daemun_exe();
    let installed = exe.is_file().then(|| {
        let out = Command::new(&exe)
            .arg("--version")
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        out.ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.split_whitespace().last().map(str::to_string))
            .unwrap_or_default()
    });
    match installed {
        Some(v) if triple(&v) > triple(VERSION) => Found::Newer(v),
        Some(v) if triple(&v) == triple(VERSION) => Found::Same,
        Some(_) => Found::Older,
        None if sc(&["query", SERVICE]).is_some() => Found::Manual,
        None if data_dir().config_file().exists() => Found::Data,
        None => Found::Nothing,
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// A value from the package's `Property` table.
fn property(package: &Path, name: &str) -> Option<Vec<u16>> {
    let query = wide(format!("SELECT `Value` FROM `Property` WHERE `Property`='{name}'").as_ref());
    let path = wide(package.as_os_str());
    let (mut db, mut view, mut record) = (0, 0, 0);
    let mut value = [0u16; 64];
    let mut len = value.len() as u32;
    // SAFETY: the handles are checked in order, the buffers outlive the calls and `len`
    // is the buffer's size.
    unsafe {
        let ok = msi::MsiOpenDatabaseW(path.as_ptr(), msi::MSIDBOPEN_READONLY, &mut db) == 0
            && msi::MsiDatabaseOpenViewW(db, query.as_ptr(), &mut view) == 0
            && msi::MsiViewExecute(view, 0) == 0
            && msi::MsiViewFetch(view, &mut record) == 0
            && msi::MsiRecordGetStringW(record, 1, value.as_mut_ptr(), &mut len) == 0;
        for handle in [record, view, db] {
            if handle != 0 {
                msi::MsiCloseHandle(handle);
            }
        }
        ok.then(|| value[..=len as usize].to_vec())
    }
}

/// A message box for what stops setup before or outside its screens.
pub fn report(why: &str) {
    let text =
        format!("{why}\n\nThe .msi and the zip of the same release install without these screens.");
    let text = wide(text.as_ref());
    let title = wide("Daemun Setup".as_ref());
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_ICONERROR,
        );
    }
}

/// The first administrator, added with `daemun admin add` once the program is installed.
#[derive(Clone)]
pub struct NewAdmin {
    pub name: String,
    pub password: String,
    pub terminal: bool,
}

#[derive(Clone)]
pub enum Action {
    Install {
        properties: Vec<(&'static str, String)>,
        admin: Option<NewAdmin>,
    },
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Installed,
    /// Installed, and the service did not stay up.
    NotStarted,
    /// Installed, and `daemun admin add` failed with this.
    NoAdmin(String),
    Removed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Installing,
    Removing,
    Admin,
    Starting,
}

/// Where the run is, for the progress bar.
#[derive(Debug, Clone, Copy, Default)]
pub struct Progress {
    pub stage: Stage,
    /// 0 to 1 within the stage.
    pub done: f32,
    total: i32,
    ticks: i32,
    step: i32,
    scripting: bool,
}

static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);

fn shared() -> std::sync::MutexGuard<'static, Option<Progress>> {
    PROGRESS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn progress() -> Progress {
    shared().unwrap_or_default()
}

fn stage(stage: Stage) {
    *shared() = Some(Progress {
        stage,
        ..Progress::default()
    });
}

/// Windows Installer's progress records ("Adding Custom Actions that report progress" in
/// its SDK): field 1 says what the other fields hold.
unsafe extern "system" fn on_message(_: *mut c_void, kind: u32, record: msi::MSIHANDLE) -> i32 {
    // SAFETY: the installer hands a valid record for the duration of the call.
    let field = |i| unsafe { msi::MsiRecordGetInteger(record, i) };
    let mut guard = shared();
    let Some(p) = guard.as_mut() else {
        return 0;
    };
    match kind & 0xff00_0000 {
        k if k == msi::INSTALLMESSAGE_PROGRESS as u32 => match field(1) {
            0 => {
                p.total = field(2);
                p.ticks = 0;
                p.step = 0;
                p.scripting = field(4) == 1;
            }
            1 => p.step = if field(3) == 1 { field(2) } else { 0 },
            2 => p.ticks += field(2),
            3 => p.total += field(2),
            _ => {}
        },
        k if k == msi::INSTALLMESSAGE_ACTIONDATA as u32 => p.ticks += p.step,
        _ => return 0,
    }
    if !p.scripting && p.total > 0 {
        let done = (p.ticks as f32 / p.total as f32).clamp(0.0, 1.0);
        p.done = p.done.max(done);
    }
    1 // IDOK
}

/// Runs `action` and waits.
pub fn run(action: Action) -> Result<Outcome, String> {
    if MSI.is_empty() {
        return Err("this build carries no MSI (set DAEMUN_MSI when building)".into());
    }
    carried(&action).map_err(|e| e.to_string())?;
    let Action::Install { admin, .. } = action else {
        return Ok(Outcome::Removed);
    };
    if let Some(admin) = admin {
        stage(Stage::Admin);
        if let Err(why) = add_admin(&admin) {
            return Ok(Outcome::NoAdmin(why));
        }
    }
    stage(Stage::Starting);
    Ok(if service_stays_up() {
        Outcome::Installed
    } else {
        Outcome::NotStarted
    })
}

/// `daemun admin add --password-stdin [--terminal] -- <name>`: the password goes through a
/// pipe, never on a command line.
fn add_admin(admin: &NewAdmin) -> Result<(), String> {
    let mut cmd = Command::new(daemun_exe());
    cmd.args(["admin", "add", "--password-stdin"]);
    if admin.terminal {
        cmd.arg("--terminal");
    }
    let mut child = cmd
        .arg("--")
        .arg(&admin.name)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("{}: {e}", daemun_exe().display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(format!("{}\n", admin.password).as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The MSI does not wait for the service, and one that cannot use its settings (a port in
/// use, say) stops a moment after it starts.
fn service_stays_up() -> bool {
    let mut running = false;
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let Some(state) = sc(&["query", SERVICE]) else {
            return false;
        };
        if state.contains("STOPPED") {
            return false;
        }
        running = state.contains("RUNNING");
    }
    running
}

fn log_path() -> PathBuf {
    std::env::temp_dir().join("daemun-setup.log")
}

fn finished(code: u32) -> io::Result<()> {
    match code {
        0 | 1641 | 3010 => Ok(()),
        code => Err(io::Error::other(format!(
            "Windows Installer {code}\n{}",
            log_path().display()
        ))),
    }
}

/// Windows Installer without its windows, reporting here and to the log.
fn quiet_installer() {
    let filter = msi::INSTALLLOGMODE_PROGRESS as u32 | msi::INSTALLLOGMODE_ACTIONDATA as u32;
    let log = wide(log_path().as_os_str());
    // SAFETY: the handler is a function and needs no context; the strings are
    // NUL-terminated.
    unsafe {
        msi::MsiSetInternalUI(msi::INSTALLUILEVEL_NONE, std::ptr::null_mut());
        msi::MsiSetExternalUIRecord(Some(on_message), filter, std::ptr::null_mut(), None);
        // Everything up to verbose, appended so a removal stays in the log.
        msi::MsiEnableLogW(
            0x1fff,
            log.as_ptr(),
            msi::INSTALLLOGATTRIBUTES_APPEND as u32,
        );
    }
}

/// Removes every installed version of this product.
fn uninstall(package: &Path) -> io::Result<()> {
    let Some(upgrade) = property(package, "UpgradeCode") else {
        return Err(io::Error::other("the package has no UpgradeCode"));
    };
    let options = wide("REBOOT=ReallySuppress".as_ref());
    let mut codes = Vec::new();
    let mut code = [0u16; 39];
    // SAFETY: `code` holds a product code and its NUL.
    while unsafe {
        msi::MsiEnumRelatedProductsW(upgrade.as_ptr(), 0, codes.len() as u32, code.as_mut_ptr())
    } == 0
    {
        codes.push(code);
    }
    for code in codes {
        // SAFETY: both strings are NUL-terminated.
        finished(unsafe {
            msi::MsiConfigureProductExW(
                code.as_ptr(),
                0,
                msi::INSTALLSTATE_ABSENT,
                options.as_ptr(),
            )
        })?;
    }
    Ok(())
}

fn install(package: &Path, properties: &[(&str, String)]) -> io::Result<()> {
    let mut options = String::from("REBOOT=ReallySuppress");
    for (name, value) in properties {
        // The screens refuse values with quotes; doubling them is the MSI's escape.
        options.push_str(&format!(" {name}=\"{}\"", value.replace('"', "\"\"")));
    }
    // The same package installed again needs `REINSTALL`.
    let installed = property(package, "ProductCode").is_some_and(|code| {
        // SAFETY: the code is NUL-terminated.
        unsafe { msi::MsiQueryProductStateW(code.as_ptr()) == msi::INSTALLSTATE_DEFAULT }
    });
    if installed {
        options.push_str(" REINSTALL=ALL REINSTALLMODE=vomus");
    }
    let (path, options) = (wide(package.as_os_str()), wide(options.as_ref()));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    finished(unsafe { msi::MsiInstallProductW(path.as_ptr(), options.as_ptr()) })
}

fn carried(action: &Action) -> io::Result<()> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("daemun-setup-{stamp}"));
    std::fs::create_dir(&dir)?;
    let package = dir.join("daemun.msi");
    std::fs::File::create_new(&package)?.write_all(MSI)?;
    // Setup runs elevated and %TEMP% belongs to the same user's other programs: hold the
    // file so they cannot swap it, and read it back.
    let mut held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(&package)?;
    let mut written = Vec::new();
    held.read_to_end(&mut written)?;
    if written != MSI {
        return Err(io::Error::other(
            "the package in the temporary folder was changed",
        ));
    }

    let _ = std::fs::remove_file(log_path());
    quiet_installer();
    let result = match action {
        Action::Remove => {
            stage(Stage::Removing);
            uninstall(&package)
        }
        Action::Install { properties, .. } => {
            stage(Stage::Installing);
            install(&package, properties)
        }
    };
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
    result
}
