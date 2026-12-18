//! SFTP path syntax: splitting, `.`/`..`, and the Windows name rules that keep a path from
//! naming a drive, a stream or a device. Which folder a path lands in, and whether links may
//! be followed there, is decided by the server's mount table (`daemun-server::fs`).

use std::io;

#[derive(Debug, thiserror::Error)]
pub enum VfsError {
    #[error("invalid path")]
    InvalidPath,
    #[error("path leaves the home directory")]
    Escape,
    #[error(transparent)]
    Io(#[from] io::Error),
}

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM1", "COM2", "COM3", "COM4", "COM5",
    "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
    "LPT9",
];

/// Windows name rules, applied by the local backend only: no reserved device names,
/// no `:` (alternate data streams), no trailing dot or space, none of `<>"|?*`.
pub fn valid_local_name(name: &str) -> bool {
    let bad_char = |c: char| matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*');
    if name.chars().any(bad_char) || name.ends_with('.') || name.ends_with(' ') {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    !RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem))
}

/// Splits an SFTP path into components, for every backend. Relative paths start at `/`,
/// and `..` at the root stays at the root. Refuses `\`, control characters and invalid UTF-8.
pub fn split(path: &[u8]) -> Result<Vec<String>, VfsError> {
    let path = std::str::from_utf8(path).map_err(|_| VfsError::InvalidPath)?;
    let mut parts: Vec<String> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name if name.chars().any(|c| c.is_control() || c == '\\') => {
                return Err(VfsError::InvalidPath);
            }
            name => parts.push(name.to_string()),
        }
    }
    Ok(parts)
}

/// [`split`] plus the Windows name rules of [`valid_local_name`].
pub fn normalize(path: &[u8]) -> Result<Vec<String>, VfsError> {
    let parts = split(path)?;
    if parts.iter().all(|p| valid_local_name(p)) {
        Ok(parts)
    } else {
        Err(VfsError::InvalidPath)
    }
}

/// The client-facing form of split components: `/a/b`, or `/` for none.
pub fn join(parts: &[String]) -> String {
    format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(p: &str) -> Vec<String> {
        normalize(p.as_bytes()).unwrap()
    }

    #[test]
    fn normalizes_dots_and_slashes() {
        assert_eq!(parts("/a/./b//c/"), ["a", "b", "c"]);
        assert_eq!(parts("a/b/../c"), ["a", "c"]);
        assert_eq!(parts("/../../x"), ["x"]);
        assert!(parts("/").is_empty());
        assert!(parts(".").is_empty());
    }

    #[test]
    fn rejects_windows_tricks() {
        for bad in [
            "/a\\..\\..\\b",
            "/C:/Windows",
            "/file.txt:stream",
            "/CON",
            "/nul.txt",
            "/com1.log",
            "/name.",
            "/name ",
            "/what?",
            "/a\u{1}b",
        ] {
            assert!(
                normalize(bad.as_bytes()).is_err(),
                "{bad} should be rejected"
            );
        }
        assert!(normalize(b"/\xff").is_err());
        assert_eq!(parts("/console.txt"), ["console.txt"]);
    }
}
