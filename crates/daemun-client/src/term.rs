//! The terminal this program runs in: raw mode, size, keyboard input and unbuffered output.

use std::fs::File;
use std::io;

use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// Terminal settings changed for this run. Dropping it puts them back, on errors and
/// panics too.
pub struct Modes(#[allow(dead_code)] sys::Saved);

impl Modes {
    /// For output a server sent: UTF-8 and escape sequences on a Windows console. Elsewhere
    /// terminals already do that.
    pub fn display() -> Self {
        Self(sys::Saved::display())
    }

    /// For a remote shell: [`Self::display`], and every key goes to the server as it is typed.
    pub fn raw() -> io::Result<Self> {
        sys::Saved::raw().map(Self)
    }
}

/// The size of the terminal, if this program runs in one.
pub fn size() -> Option<Size> {
    sys::size().filter(|s| s.cols > 0 && s.rows > 0)
}

/// Reports every size other than `last` that the terminal is given from now on.
pub fn sizes(mut last: Size) -> io::Result<mpsc::Receiver<Size>> {
    let mut resized = sys::Resized::new()?;
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        loop {
            resized.wait().await;
            if let Some(now) = size().filter(|now| *now != last) {
                last = now;
                if tx.send(now).await.is_err() {
                    return;
                }
            }
        }
    });
    Ok(rx)
}

/// Standard input as it arrives. The channel closes at end of input.
pub fn input() -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel(4);
    // A thread of its own: a read from a terminal cannot be cancelled, and the program must
    // be able to end while one is waiting.
    std::thread::spawn(move || {
        let mut input = sys::Input::new();
        while let Ok(data) = input.read() {
            if data.is_empty() || tx.blocking_send(data).is_err() {
                return;
            }
        }
    });
    rx
}

/// Standard output and error without Rust's text layer, which refuses bytes that are not
/// UTF-8 on a Windows console.
pub fn outputs() -> io::Result<(File, File)> {
    #[cfg(unix)]
    use std::os::fd::AsFd as Handle;
    #[cfg(windows)]
    use std::os::windows::io::AsHandle as Handle;
    #[cfg(unix)]
    let (out, err) = (
        io::stdout().as_fd().try_clone_to_owned()?,
        io::stderr().as_fd().try_clone_to_owned()?,
    );
    #[cfg(windows)]
    let (out, err) = (
        io::stdout().as_handle().try_clone_to_owned()?,
        io::stderr().as_handle().try_clone_to_owned()?,
    );
    Ok((out.into(), err.into()))
}

#[cfg(unix)]
mod sys {
    use std::io::{self, Read};

    use tokio::signal::unix::{Signal, SignalKind, signal};

    use super::Size;

    /// The terminal's settings before this program, or nothing to put back.
    pub struct Saved(Option<libc::termios>);

    impl Saved {
        pub fn display() -> Self {
            Self(None)
        }

        pub fn raw() -> io::Result<Self> {
            // SAFETY: termios is plain data, and tcgetattr fills it before it is used.
            let mut before: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: a valid descriptor number and a pointer to a live termios.
            if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut before) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut raw = before;
            // SAFETY: only changes the flags of our copy.
            unsafe { libc::cfmakeraw(&mut raw) };
            set(&raw)?;
            Ok(Self(Some(before)))
        }
    }

    impl Drop for Saved {
        fn drop(&mut self) {
            if let Some(before) = &self.0 {
                let _ = set(before);
            }
        }
    }

    fn set(to: &libc::termios) -> io::Result<()> {
        // SAFETY: a valid descriptor number and a termios that tcgetattr filled.
        match unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, to) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn size() -> Option<Size> {
        // SAFETY: winsize is plain data; TIOCGWINSZ fills it on success, and only then is it read.
        unsafe {
            let mut w: libc::winsize = std::mem::zeroed();
            [libc::STDOUT_FILENO, libc::STDIN_FILENO]
                .into_iter()
                .any(|fd| libc::ioctl(fd, libc::TIOCGWINSZ, &mut w) == 0)
                .then_some(Size {
                    cols: w.ws_col,
                    rows: w.ws_row,
                })
        }
    }

    pub struct Resized(Signal);

    impl Resized {
        pub fn new() -> io::Result<Self> {
            signal(SignalKind::window_change()).map(Self)
        }

        pub async fn wait(&mut self) {
            self.0.recv().await;
        }
    }

    pub struct Input;

    impl Input {
        pub fn new() -> Self {
            Self
        }

        pub fn read(&mut self) -> io::Result<Vec<u8>> {
            super::read_stdin(|buf| io::stdin().lock().read(buf))
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::io::{self, Read};
    use std::ptr;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, DISABLE_NEWLINE_AUTO_RETURN, ENABLE_ECHO_INPUT,
        ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT,
        ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
        GetConsoleOutputCP, GetConsoleScreenBufferInfo, GetStdHandle, ReadConsoleW,
        STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
        SetConsoleOutputCP,
    };

    use super::Size;

    const UTF8: u32 = 65001;

    /// A standard handle that is a console, and its mode.
    fn console(which: STD_HANDLE) -> Option<(HANDLE, CONSOLE_MODE)> {
        let mut mode = 0;
        // SAFETY: GetConsoleMode fails, without touching anything, on a handle that is not a
        // console, a missing one included.
        unsafe {
            let handle = GetStdHandle(which);
            (GetConsoleMode(handle, &mut mode) != 0).then_some((handle, mode))
        }
    }

    fn set_mode(handle: HANDLE, mode: CONSOLE_MODE) -> io::Result<()> {
        // SAFETY: a console handle of this process, checked by `console`.
        match unsafe { SetConsoleMode(handle, mode) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Console modes and output code page before this program.
    pub struct Saved {
        modes: Vec<(HANDLE, CONSOLE_MODE)>,
        code_page: u32,
    }

    impl Saved {
        pub fn display() -> Self {
            Self::output(ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING)
        }

        pub fn raw() -> io::Result<Self> {
            let mut saved = Self::output(
                ENABLE_PROCESSED_OUTPUT
                    | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                    | DISABLE_NEWLINE_AUTO_RETURN,
            );
            if let Some((handle, mode)) = console(STD_INPUT_HANDLE) {
                // Remembered first, so that a failure below puts everything back.
                saved.modes.push((handle, mode));
                let keys = mode & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT);
                // Before Windows 10 there are no escape sequences: arrow keys stay local, the
                // rest works.
                set_mode(handle, keys | ENABLE_VIRTUAL_TERMINAL_INPUT)
                    .or_else(|_| set_mode(handle, keys))?;
            }
            Ok(saved)
        }

        fn output(flags: CONSOLE_MODE) -> Self {
            let mut modes = Vec::new();
            for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                if let Some((handle, mode)) = console(which) {
                    modes.push((handle, mode));
                    // Refused before Windows 10; text still shows.
                    let _ = set_mode(handle, mode | flags);
                }
            }
            // SAFETY: no pointers; without a console these fail and change nothing.
            let code_page = unsafe {
                let before = GetConsoleOutputCP();
                SetConsoleOutputCP(UTF8);
                before
            };
            Self { modes, code_page }
        }
    }

    impl Drop for Saved {
        fn drop(&mut self) {
            // Backwards: output and error are usually one console, whose first mode counts.
            for (handle, mode) in self.modes.iter().rev() {
                let _ = set_mode(*handle, *mode);
            }
            if self.code_page != 0 {
                // SAFETY: no pointers.
                unsafe { SetConsoleOutputCP(self.code_page) };
            }
        }
    }

    pub fn size() -> Option<Size> {
        let (handle, _) = console(STD_OUTPUT_HANDLE)?;
        // SAFETY: plain data that the call fills on success, and only then is it read.
        let window = unsafe {
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            if GetConsoleScreenBufferInfo(handle, &mut info) == 0 {
                return None;
            }
            info.srWindow
        };
        Some(Size {
            cols: u16::try_from(window.Right - window.Left + 1).ok()?,
            rows: u16::try_from(window.Bottom - window.Top + 1).ok()?,
        })
    }

    /// Windows reports a new size only among the key events that `ReadConsoleW` swallows,
    /// so the size is looked at now and then.
    pub struct Resized(tokio::time::Interval);

    impl Resized {
        pub fn new() -> io::Result<Self> {
            Ok(Self(tokio::time::interval(Duration::from_millis(300))))
        }

        pub async fn wait(&mut self) {
            self.0.tick().await;
        }
    }

    /// Console keys as UTF-8. Rust's own console input would take Ctrl+Z for the end.
    pub struct Input {
        /// First half of a surrogate pair whose second half has not been read yet.
        half: Option<u16>,
    }

    impl Input {
        pub fn new() -> Self {
            Self { half: None }
        }

        pub fn read(&mut self) -> io::Result<Vec<u8>> {
            let Some((handle, mode)) = console(STD_INPUT_HANDLE) else {
                return super::read_stdin(|buf| io::stdin().lock().read(buf));
            };
            if mode & ENABLE_LINE_INPUT != 0 {
                return super::read_stdin(|buf| io::stdin().lock().read(buf));
            }
            loop {
                let mut buf = [0u16; 1024];
                let mut n = 0;
                // SAFETY: the buffer is as long as said, and the last pointer may be null.
                let ok = unsafe {
                    ReadConsoleW(
                        handle,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        &mut n,
                        ptr::null(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut units: Vec<u16> = self.half.take().into_iter().collect();
                units.extend_from_slice(&buf[..n as usize]);
                self.half = units.pop_if(|u| (0xD800..0xDC00).contains(u));
                if !units.is_empty() {
                    return Ok(String::from_utf16_lossy(&units).into_bytes());
                }
            }
        }
    }
}

fn read_stdin(read: impl FnOnce(&mut [u8]) -> io::Result<usize>) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; 32 * 1024];
    let n = read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}
