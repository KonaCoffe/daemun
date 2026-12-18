//! Whether log lines written to the console may carry ANSI colours.

use std::io::IsTerminal;

#[derive(Clone, Copy)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// True when `stream` is a console, `NO_COLOR` is unset and, on Windows, the console
/// takes escape sequences. A prompt opened with "Run as administrator" is the classic
/// console, which prints them as text until asked to read them.
pub fn colors(stream: Stream) -> bool {
    let console = match stream {
        Stream::Stdout => std::io::stdout().is_terminal(),
        Stream::Stderr => std::io::stderr().is_terminal(),
    };
    console && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()) && escapes_on(stream)
}

#[cfg(windows)]
fn escapes_on(stream: Stream) -> bool {
    use windows::Win32::System::Console::{
        CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
        STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
    };
    let which = match stream {
        Stream::Stdout => STD_OUTPUT_HANDLE,
        Stream::Stderr => STD_ERROR_HANDLE,
    };
    // SAFETY: the standard handle belongs to this process; only its console mode is read
    // and set.
    unsafe {
        let Ok(handle) = GetStdHandle(which) else {
            return false;
        };
        let mut mode = CONSOLE_MODE::default();
        if GetConsoleMode(handle, &mut mode).is_err() {
            return false;
        }
        mode.contains(ENABLE_VIRTUAL_TERMINAL_PROCESSING)
            || SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    }
}

#[cfg(not(windows))]
fn escapes_on(_: Stream) -> bool {
    true
}
