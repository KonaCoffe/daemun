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
    pub fn delete_by_handle(file: &File, _path: &Path) -> io::Result<()> {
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

/// Linux and macOS: the same guarantees from file descriptors. The final path comes from
/// `/proc/self/fd` (Linux) or `F_GETPATH` (macOS); a link is opened itself with
/// `O_PATH | O_NOFOLLOW` (Linux) or `O_SYMLINK` (macOS); deletion goes through the parent
/// folder's descriptor and only after the entry there is still the inode that was checked.
#[cfg(unix)]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    fn cstr(p: &Path) -> io::Result<CString> {
        CString::new(p.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
    }

    /// Opens anything (file, folder, FIFO, link) to read its attributes, without needing
    /// read access to it and without blocking on a FIFO.
    pub fn open_meta(path: &Path, follow: bool) -> io::Result<File> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let flags = libc::O_EVTONLY | libc::O_NONBLOCK | if follow { 0 } else { libc::O_SYMLINK };
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let flags = libc::O_PATH | if follow { 0 } else { libc::O_NOFOLLOW };
        OpenOptions::new().read(true).custom_flags(flags).open(path)
    }

    /// Opens an entry (never its link target) so it can be deleted through the handle.
    pub fn open_for_delete(path: &Path) -> io::Result<File> {
        open_meta(path, false)
    }

    /// Unix has no share modes: other handles may always read and write.
    pub fn share_all(_opts: &mut OpenOptions) {}

    /// The path the descriptor really refers to after every link.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn final_path(file: &File, _path: &Path) -> io::Result<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
        // SAFETY: F_GETPATH writes at most MAXPATHLEN bytes into `buf`, which is larger.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        buf.truncate(n);
        Ok(PathBuf::from(std::ffi::OsString::from_vec(buf)))
    }

    /// The path the descriptor really refers to after every link.
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    pub fn final_path(file: &File, _path: &Path) -> io::Result<PathBuf> {
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    /// Deletes the entry at `path` if it is still the one `file` refers to (a link, not
    /// its target). Unix cannot unlink through a descriptor, so the parent folder is opened
    /// and the entry compared by device and inode right before `unlinkat`.
    pub fn delete_by_handle(file: &File, path: &Path) -> io::Result<()> {
        let meta = file.metadata()?;
        let parent = path.parent().ok_or(io::ErrorKind::NotFound)?;
        let name = cstr(Path::new(path.file_name().ok_or(io::ErrorKind::NotFound)?))?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            })?;
        // SAFETY: `st` is written by fstatat on success; `name` is NUL-terminated.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == -1
        {
            return Err(io::Error::last_os_error());
        }
        if st.st_dev as u64 != meta.dev() || st.st_ino as u64 != meta.ino() {
            return Err(io::Error::other(
                "the entry changed while it was being deleted",
            ));
        }
        let flags = if meta.is_dir() { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: the folder descriptor is open and `name` is NUL-terminated.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Renames without ever replacing an existing entry (SFTP v3 rename semantics),
    /// atomically where the file system supports it.
    pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
        let (f, t) = (cstr(from)?, cstr(to)?);
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: both are NUL-terminated paths that outlive the call.
        let r = unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        // SAFETY: both are NUL-terminated paths that outlive the call.
        let r = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                f.as_ptr(),
                libc::AT_FDCWD,
                t.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android"
        )))]
        let r: libc::c_int = {
            let _ = (&f, &t);
            -1
        };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            // The file system cannot do it atomically: check, then rename.
            Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP) | None => {
                if to.symlink_metadata().is_ok() {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                std::fs::rename(from, to)
            }
            _ => Err(e),
        }
    }
}

#[cfg(not(any(windows, unix)))]
compile_error!("Daemun runs on Windows, Linux and macOS");

pub use imp::*;

/// A final path in the form used for prefix checks: `\\?\` and `\\?\UNC\` removed,
/// lower case, `\` separators, no trailing separator.
#[cfg(windows)]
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

/// A final path in the form used for prefix checks: as it is (Unix names are compared
/// exactly), no trailing `/`. The root `/` becomes the empty string.
#[cfg(not(windows))]
pub fn compare_key(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches('/').to_string()
}

#[cfg(windows)]
const SEP: char = '\\';
#[cfg(not(windows))]
const SEP: char = '/';

/// The components of `path` below `root` (both [`compare_key`] forms), or `None` if outside.
pub fn below(root_key: &str, path_key: &str, path: &Path) -> Option<Vec<String>> {
    let rest = path_key.strip_prefix(root_key)?;
    if !(rest.is_empty() || rest.starts_with(SEP)) {
        return None;
    }
    // Take the components from the original (not lower-cased) path, by count.
    let depth = rest.split(SEP).filter(|c| !c.is_empty()).count();
    let original = path.to_string_lossy();
    #[cfg(windows)]
    let seps: &[char] = &['\\', '/'];
    #[cfg(not(windows))]
    let seps: &[char] = &['/'];
    let parts: Vec<String> = original
        .split(seps)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    Some(parts[parts.len().saturating_sub(depth)..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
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

    #[cfg(unix)]
    #[test]
    fn unix_keys_are_exact() {
        let root = compare_key(Path::new("/srv/Pub/"));
        assert_eq!(root, "/srv/Pub");
        let p = Path::new("/srv/Pub/보고서/A.txt");
        assert_eq!(
            below(&root, &compare_key(p), p),
            Some(vec!["보고서".to_string(), "A.txt".to_string()])
        );
        // Another case is another folder on Unix.
        let q = Path::new("/srv/pub/a");
        assert_eq!(below(&root, &compare_key(q), q), None);
        let r = Path::new("/srv/Public/a");
        assert_eq!(below(&root, &compare_key(r), r), None);
        assert_eq!(
            below(&compare_key(Path::new("/")), "/x", Path::new("/x")),
            Some(vec!["x".into()])
        );
    }
}
