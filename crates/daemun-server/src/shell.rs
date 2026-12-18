//! Shell and command channels for accounts with the `shell` right (docs/DESIGN.md §17).
//!
//! Commands run as the service's own account, in the user's home folder, inside a job
//! object that dies with the channel. With a pty they get a ConPTY console; without one,
//! plain pipes (stderr apart).

use std::io::Write;
use std::path::PathBuf;

use russh::server::Msg;
use russh::{Channel, ChannelMsg};
use tokio::io::AsyncWriteExt;

/// Terminal size from `pty-req` / `window-change`.
#[derive(Debug, Clone, Copy)]
pub struct PtySize {
    pub cols: u32,
    pub rows: u32,
}

pub struct Spec {
    /// `None` for an interactive shell.
    pub command: Option<String>,
    pub pty: Option<PtySize>,
    pub home: PathBuf,
    pub user: String,
}

/// Runs the process and relays it over `channel` until it exits or the client goes away.
pub async fn run(channel: Channel<Msg>, spec: Spec) {
    let (mut rx, tx) = channel.split();
    let mut child = match sys::Child::spawn(&spec) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(user = %spec.user, error = %e, "cannot start the command");
            let msg = format!("daemun: cannot start the command: {e}\r\n");
            let _ = tx.extended_data_bytes(1, msg.into_bytes()).await;
            let _ = tx.exit_status(127).await;
            let _ = tx.eof().await;
            let _ = tx.close().await;
            return;
        }
    };

    let rt = tokio::runtime::Handle::current();
    let mut pumps = Vec::new();
    for (pipe, ext) in [(child.stdout.take(), None), (child.stderr.take(), Some(1))] {
        let Some(mut pipe) = pipe else { continue };
        let mut out = tx.make_writer_ext(ext);
        let rt = rt.clone();
        pumps.push(std::thread::spawn(move || {
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                match std::io::Read::read(&mut pipe, &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if rt.block_on(out.write_all(&buf[..n])).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = rt.block_on(out.flush());
        }));
    }

    // Writes to the child's stdin happen on their own thread: a child that stops
    // reading must not stall the channel.
    let (stdin_tx, stdin_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            while let Ok(chunk) = stdin_rx.recv() {
                if stdin.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
    }
    let mut stdin_tx = Some(stdin_tx);

    let waiter = child.waiter();
    let mut exited = tokio::task::spawn_blocking(move || waiter.wait());
    let code = loop {
        tokio::select! {
            code = &mut exited => break code.ok().flatten(),
            msg = rx.wait() => match msg {
                Some(ChannelMsg::Data { data }) => {
                    if let Some(s) = &stdin_tx {
                        let _ = s.send(data.to_vec());
                    }
                }
                // The client has no more input; the command keeps running.
                // A console has no end of input, so a pty keeps its input open.
                Some(ChannelMsg::Eof) => {
                    if !child.has_console() {
                        stdin_tx = None;
                    }
                }
                Some(ChannelMsg::WindowChange { col_width, row_height, .. }) => {
                    child.resize(PtySize { cols: col_width, rows: row_height });
                }
                Some(_) => {}
                // The client went away or the session was ended: stop everything.
                None => {
                    child.terminate();
                    break None;
                }
            },
        }
    };
    drop(stdin_tx);
    // Background processes it left behind go with it, then the output drains.
    child.terminate();
    child.close_console();
    // Output still in the pipes comes out now. A process that slipped out of the job
    // may hold them open for long, so this waits a little, not for it.
    let drained = async {
        for p in pumps {
            let _ = tokio::task::spawn_blocking(move || p.join()).await;
        }
    };
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), drained).await;
    if let Some(code) = code {
        let _ = tx.exit_status(code).await;
    }
    let _ = tx.eof().await;
    let _ = tx.close().await;
}

/// Input to a terminal that is not an SSH channel (the web console, §24).
#[derive(Debug)]
pub enum TermInput {
    Data(Vec<u8>),
    Resize(PtySize),
}

/// Output of such a terminal. `Exit` comes last, after the output has drained.
#[derive(Debug)]
pub enum TermOutput {
    Data(Vec<u8>),
    /// The exit code, or `None` when the terminal was ended from our side.
    Exit(Option<u32>),
}

/// The two ends of a running terminal. Dropping `input` ends every process in it.
pub struct TermIo {
    pub input: tokio::sync::mpsc::Sender<TermInput>,
    pub output: tokio::sync::mpsc::Receiver<TermOutput>,
}

/// Starts `spec` with the same process handling as an SSH shell (ConPTY, job object) but
/// relays it over channels instead of an SSH channel.
pub fn spawn_terminal(spec: Spec) -> std::io::Result<TermIo> {
    use tokio::sync::mpsc;

    let mut child = sys::Child::spawn(&spec)?;
    let (out_tx, out_rx) = mpsc::channel::<TermOutput>(64);
    let (in_tx, mut in_rx) = mpsc::channel::<TermInput>(256);

    let mut pumps = Vec::new();
    for mut pipe in [child.stdout.take(), child.stderr.take()]
        .into_iter()
        .flatten()
    {
        let out = out_tx.clone();
        pumps.push(std::thread::spawn(move || {
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                match std::io::Read::read(&mut pipe, &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        // Blocks while the browser is slow: the console waits with it.
                        if out
                            .blocking_send(TermOutput::Data(buf[..n].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        }));
    }

    let (stdin_tx, stdin_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            while let Ok(chunk) = stdin_rx.recv() {
                if stdin.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
    }

    tokio::spawn(async move {
        let waiter = child.waiter();
        let mut exited = tokio::task::spawn_blocking(move || waiter.wait());
        let code = loop {
            tokio::select! {
                code = &mut exited => break code.ok().flatten(),
                msg = in_rx.recv() => match msg {
                    Some(TermInput::Data(d)) => {
                        let _ = stdin_tx.send(d);
                    }
                    Some(TermInput::Resize(size)) => child.resize(size),
                    // The other side went away: stop everything.
                    None => {
                        child.terminate();
                        break None;
                    }
                },
            }
        };
        drop(stdin_tx);
        child.terminate();
        child.close_console();
        let drained = async {
            for p in pumps {
                let _ = tokio::task::spawn_blocking(move || p.join()).await;
            }
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), drained).await;
        let _ = out_tx.send(TermOutput::Exit(code)).await;
    });
    Ok(TermIo {
        input: in_tx,
        output: out_rx,
    })
}

/// The command line for `cmd.exe`. The client's command goes in as typed: quoting it
/// again would break pipes and redirections.
fn command_line(spec: &Spec) -> String {
    let comspec =
        std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
    match &spec.command {
        Some(cmd) => format!("\"{comspec}\" /d /s /c \"{cmd}\""),
        None => format!("\"{comspec}\" /d"),
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{
        HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Console::{
        COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    use super::{PtySize, Spec};

    pub struct Child {
        process: Arc<OwnedHandle>,
        job: OwnedHandle,
        console: Option<HPCON>,
        pub stdin: Option<File>,
        pub stdout: Option<File>,
        pub stderr: Option<File>,
    }

    // HPCON is an opaque handle used from one task at a time.
    unsafe impl Send for Child {}

    pub struct Waiter(Arc<OwnedHandle>);

    impl Waiter {
        /// Blocks until the process exits and returns its exit code.
        pub fn wait(&self) -> Option<u32> {
            let h = self.0.as_raw_handle() as HANDLE;
            unsafe {
                if WaitForSingleObject(h, INFINITE) != WAIT_OBJECT_0 {
                    return None;
                }
                let mut code = 0u32;
                (GetExitCodeProcess(h, &mut code) != 0).then_some(code)
            }
        }
    }

    fn coord(size: PtySize) -> COORD {
        // Clients without a terminal (`ssh -tt` from a pipe) send 0 x 0.
        let fit = |n: u32, default: u32| {
            if n == 0 {
                default
            } else {
                n.min(i16::MAX as u32)
            }
        };
        COORD {
            X: fit(size.cols, 80) as i16,
            Y: fit(size.rows, 24) as i16,
        }
    }

    /// A pipe whose `child` end is inheritable and whose `ours` end is not.
    fn pipe(child_reads: bool) -> std::io::Result<(OwnedHandle, OwnedHandle)> {
        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        unsafe {
            if CreatePipe(&mut read, &mut write, std::ptr::null(), 0) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let (read, write) = (
                OwnedHandle::from_raw_handle(read as RawHandle),
                OwnedHandle::from_raw_handle(write as RawHandle),
            );
            let (child, ours) = if child_reads {
                (read, write)
            } else {
                (write, read)
            };
            if SetHandleInformation(
                child.as_raw_handle() as HANDLE,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok((child, ours))
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// The service's environment plus `DAEMUN_SSH_USER`, so `daemun service restart`
    /// knows it runs inside a session.
    fn environment(user: &str) -> Vec<u16> {
        let mut vars: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("DAEMUN_SSH_USER"))
            .collect();
        vars.push(("DAEMUN_SSH_USER".into(), user.into()));
        vars.sort_by_key(|(k, _)| k.to_uppercase());
        let mut block = Vec::new();
        for (k, v) in vars {
            block.extend(format!("{k}={v}").encode_utf16());
            block.push(0);
        }
        block.push(0);
        block
    }

    fn job() -> std::io::Result<OwnedHandle> {
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(h as RawHandle);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            // Breakaway lets `daemun service restart` outlive the session it was typed in.
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            if SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of_val(&info) as u32,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    struct AttrList(Vec<u8>);

    impl AttrList {
        fn new(count: u32) -> std::io::Result<Self> {
            let mut size = 0usize;
            unsafe {
                InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &mut size);
                let mut buf = vec![0u8; size];
                if InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), count, 0, &mut size)
                    == 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(Self(buf))
            }
        }

        fn ptr(&mut self) -> *mut core::ffi::c_void {
            self.0.as_mut_ptr().cast()
        }

        /// `value` must outlive the process creation.
        unsafe fn set(
            &mut self,
            attr: u32,
            value: *const core::ffi::c_void,
            size: usize,
        ) -> std::io::Result<()> {
            unsafe {
                if UpdateProcThreadAttribute(
                    self.ptr(),
                    0,
                    attr as usize,
                    value,
                    size,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                ) == 0
                {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        }
    }

    impl Drop for AttrList {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.ptr()) }
        }
    }

    impl Child {
        pub fn spawn(spec: &Spec) -> std::io::Result<Self> {
            let job = job()?;
            let mut attrs = AttrList::new(1)?;
            let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;

            let mut console: Option<HPCON> = None;
            let (stdin, stdout, stderr);
            // Kept open until CreateProcessW has duplicated them into the child.
            let child_ends: Vec<OwnedHandle>;
            let inherit_list: Vec<HANDLE>;
            if let Some(size) = spec.pty {
                let (in_child, in_ours) = pipe(true)?;
                let (out_child, out_ours) = pipe(false)?;
                let mut hpc: HPCON = 0;
                let hr = unsafe {
                    CreatePseudoConsole(
                        coord(size),
                        in_child.as_raw_handle() as HANDLE,
                        out_child.as_raw_handle() as HANDLE,
                        0,
                        &mut hpc,
                    )
                };
                if hr < 0 {
                    return Err(std::io::Error::from_raw_os_error(hr));
                }
                console = Some(hpc);
                // The console now holds its own copies.
                drop((in_child, out_child));
                // Without this the child would use the service's std handles instead
                // of the console.
                si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
                si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
                si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
                unsafe {
                    attrs.set(
                        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                        hpc as *const core::ffi::c_void,
                        std::mem::size_of::<HPCON>(),
                    )?;
                }
                stdin = Some(File::from(in_ours));
                stdout = Some(File::from(out_ours));
                stderr = None;
                child_ends = Vec::new();
                inherit_list = Vec::new();
            } else {
                let (in_child, in_ours) = pipe(true)?;
                let (out_child, out_ours) = pipe(false)?;
                let (err_child, err_ours) = pipe(false)?;
                si.StartupInfo.hStdInput = in_child.as_raw_handle() as HANDLE;
                si.StartupInfo.hStdOutput = out_child.as_raw_handle() as HANDLE;
                si.StartupInfo.hStdError = err_child.as_raw_handle() as HANDLE;
                inherit_list = vec![
                    si.StartupInfo.hStdInput,
                    si.StartupInfo.hStdOutput,
                    si.StartupInfo.hStdError,
                ];
                // Only these three are inherited, not every inheritable handle the
                // service has open at that moment.
                unsafe {
                    attrs.set(
                        PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                        inherit_list.as_ptr().cast(),
                        std::mem::size_of_val(inherit_list.as_slice()),
                    )?;
                }
                stdin = Some(File::from(in_ours));
                stdout = Some(File::from(out_ours));
                stderr = Some(File::from(err_ours));
                child_ends = vec![in_child, out_child, err_child];
            }
            si.lpAttributeList = attrs.ptr();

            let mut cmdline = wide(&super::command_line(spec));
            let env = environment(&spec.user);
            let dir = wide(&spec.home.to_string_lossy());
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            // CREATE_NO_WINDOW would give a pty child a hidden console of its own
            // instead of the pseudo console.
            let flags = EXTENDED_STARTUPINFO_PRESENT
                | CREATE_UNICODE_ENVIRONMENT
                | CREATE_SUSPENDED
                | if console.is_some() {
                    0
                } else {
                    CREATE_NO_WINDOW
                };
            let ok = unsafe {
                CreateProcessW(
                    std::ptr::null(),
                    cmdline.as_mut_ptr(),
                    std::ptr::null::<SECURITY_ATTRIBUTES>(),
                    std::ptr::null::<SECURITY_ATTRIBUTES>(),
                    i32::from(console.is_none()),
                    flags,
                    env.as_ptr().cast(),
                    dir.as_ptr(),
                    &si.StartupInfo,
                    &mut pi,
                )
            };
            drop(child_ends);
            drop(inherit_list);
            if ok == 0 {
                let e = std::io::Error::last_os_error();
                if let Some(hpc) = console {
                    unsafe { ClosePseudoConsole(hpc) };
                }
                return Err(e);
            }
            let process = unsafe { OwnedHandle::from_raw_handle(pi.hProcess as RawHandle) };
            let thread = unsafe { OwnedHandle::from_raw_handle(pi.hThread as RawHandle) };
            // Into the job before it runs, so nothing it starts can slip out.
            unsafe {
                if AssignProcessToJobObject(job.as_raw_handle() as HANDLE, pi.hProcess) == 0 {
                    let e = std::io::Error::last_os_error();
                    TerminateJobObject(job.as_raw_handle() as HANDLE, 1);
                    windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 1);
                    if let Some(hpc) = console {
                        ClosePseudoConsole(hpc);
                    }
                    return Err(e);
                }
                ResumeThread(thread.as_raw_handle() as HANDLE);
            }
            Ok(Self {
                process: Arc::new(process),
                job,
                console,
                stdin,
                stdout,
                stderr,
            })
        }

        pub fn waiter(&self) -> Waiter {
            Waiter(self.process.clone())
        }

        pub fn has_console(&self) -> bool {
            self.console.is_some()
        }

        pub fn resize(&self, size: PtySize) {
            if let Some(hpc) = self.console {
                unsafe { ResizePseudoConsole(hpc, coord(size)) };
            }
        }

        /// Ends every process in the job.
        pub fn terminate(&self) {
            unsafe { TerminateJobObject(self.job.as_raw_handle() as HANDLE, 1) };
        }

        /// Closes the console so its output pipe reaches end of file.
        pub fn close_console(&mut self) {
            if let Some(hpc) = self.console.take() {
                // Older builds block here until the output is read; the pumps keep reading.
                std::thread::spawn(move || unsafe { ClosePseudoConsole(hpc) });
            }
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            self.close_console();
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::{PtySize, Spec};

    pub struct Child {
        pub stdin: Option<std::fs::File>,
        pub stdout: Option<std::fs::File>,
        pub stderr: Option<std::fs::File>,
    }
    pub struct Waiter;
    impl Waiter {
        pub fn wait(&self) -> Option<u32> {
            None
        }
    }
    impl Child {
        pub fn spawn(_: &Spec) -> std::io::Result<Self> {
            Err(std::io::Error::other("shells run on Windows only"))
        }
        pub fn waiter(&self) -> Waiter {
            Waiter
        }
        pub fn has_console(&self) -> bool {
            false
        }
        pub fn resize(&self, _: PtySize) {}
        pub fn terminate(&self) {}
        pub fn close_console(&mut self) {}
    }
}
