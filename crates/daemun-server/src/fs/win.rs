//! Handle-based file operations. The checks in this module work on an open handle, so a
//! link swapped between the check and the use cannot redirect the operation
//! (docs/DESIGN.md §16.8, TOCTOU).

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileDispositionInfo, GetFinalPathNameByHandleW, MoveFileExW,
        SetFileInformationByHandle, VOLUME_NAME_DOS,
    };

    const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

    /// Opens anything (file or directory) to read its attributes. With `follow = false`
    /// a link is opened itself instead of its target.
    pub fn open_meta(path: &Path, follow: bool) -> io::Result<File> {
        let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
        if !follow {
            flags |= FILE_FLAG_OPEN_REPARSE_POINT;
        }
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_ALL)
            .custom_flags(flags)
            .open(path)
    }

    /// Opens an entry (never its link target) so it can be deleted through the handle.
    pub fn open_for_delete(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    /// Lets other handles keep reading and writing the file, as Explorer does.
    pub fn share_all(opts: &mut OpenOptions) {
        opts.share_mode(SHARE_ALL);
    }

    /// The path the handle really refers to after every link: `\\?\C:\...` or `\\?\UNC\...`.
    pub fn final_path(file: &File, _path: &Path) -> io::Result<PathBuf> {
        let handle = file.as_raw_handle();
        let mut buf = vec![0u16; 512];
        loop {
            // SAFETY: `buf` is valid for `buf.len()` u16s and the handle is open.
            let n = unsafe {
                GetFinalPathNameByHandleW(
                    handle,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            } as usize;
            if n == 0 {
                return Err(io::Error::last_os_error());
            }
            if n < buf.len() {
                buf.truncate(n);
                return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
            }
            buf.resize(n + 1, 0);
        }
    }

    /// Deletes exactly the entry the handle refers to (a link, not its target).
    pub fn delete_by_handle(file: &File) -> io::Result<()> {
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: `info` is a valid FILE_DISPOSITION_INFO and outlives the call.
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Renames without ever replacing an existing entry (SFTP v3 rename semantics).
    pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
        let wide = |p: &Path| -> Vec<u16> {
            use std::os::windows::ffi::OsStrExt;
            p.as_os_str().encode_wide().chain([0]).collect()
        };
        let (f, t) = (wide(from), wide(to));
        // SAFETY: both are NUL-terminated wide strings that outlive the call.
        if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn open_meta(path: &Path, _follow: bool) -> io::Result<File> {
        File::open(path)
    }
    pub fn open_for_delete(path: &Path) -> io::Result<File> {
        File::open(path)
    }
    pub fn share_all(_opts: &mut OpenOptions) {}
    pub fn final_path(_file: &File, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }
    pub fn delete_by_handle(_file: &File) -> io::Result<()> {
        Err(io::Error::other("not supported on this platform"))
    }
    pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
        if to.exists() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        std::fs::rename(from, to)
    }
}

pub use imp::*;

/// A final path in the form used for prefix checks: `\\?\` and `\\?\UNC\` removed,
/// lower case, `\` separators, no trailing separator.
pub fn compare_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    };
    s.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// The components of `path` below `root` (both [`compare_key`] forms), or `None` if outside.
pub fn below(root_key: &str, path_key: &str, path: &Path) -> Option<Vec<String>> {
    let rest = path_key.strip_prefix(root_key)?;
    if !(rest.is_empty() || rest.starts_with('\\')) {
        return None;
    }
    // Take the components from the original (not lower-cased) path, by count.
    let depth = rest.split('\\').filter(|c| !c.is_empty()).count();
    let original = path.to_string_lossy();
    let parts: Vec<String> = original
        .split(['\\', '/'])
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    Some(parts[parts.len().saturating_sub(depth)..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_keys_and_prefixes() {
        let root = compare_key(Path::new(r"\\?\D:\Pub\"));
        assert_eq!(root, r"d:\pub");
        assert_eq!(compare_key(Path::new(r"\\?\UNC\nas\in\X")), r"\\nas\in\x");
        let p = Path::new(r"\\?\D:\pub\보고서\A.txt");
        assert_eq!(
            below(&root, &compare_key(p), p),
            Some(vec!["보고서".to_string(), "A.txt".to_string()])
        );
        let q = Path::new(r"\\?\D:\public\a");
        assert_eq!(below(&root, &compare_key(q), q), None);
        assert_eq!(below(&root, &root, Path::new(r"D:\Pub")), Some(vec![]));
    }
}
