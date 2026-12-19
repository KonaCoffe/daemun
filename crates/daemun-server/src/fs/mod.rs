//! The file layer under SFTP: mount tables, the local backend, links and quotas
//! (docs/DESIGN.md §16). `sftp.rs` talks only to [`UserFs`].

pub mod mounts;
pub mod quota;
pub mod win;

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use daemun_core::lnk::{self, LnkTarget};
use daemun_core::vfs;
use russh_sftp::protocol::FileAttributes;

use crate::State;
use mounts::{MountPoint, MountTable};

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("no such file or folder")]
    NotFound,
    #[error("{0}")]
    Denied(String),
    #[error("already exists")]
    Exists,
    #[error("invalid file name")]
    InvalidName,
    #[error("quota exceeded")]
    QuotaExceeded,
    #[error("{0}")]
    Failure(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl FsError {
    pub fn denied() -> Self {
        FsError::Denied("not permitted for this account".into())
    }
}

pub type FsResult<T> = Result<T, FsError>;

/// Shortcuts that point at shortcuts are followed this deep.
const MAX_LNK_DEPTH: usize = 8;

fn is_lnk(name: &str) -> bool {
    // Bytes, not a str slice: four bytes from the end can fall inside a Hangul character.
    let b = name.as_bytes();
    b.len() > 4 && b[b.len() - 4..].eq_ignore_ascii_case(b".lnk")
}

/// Reads a shortcut file's target as a real path.
fn lnk_target(file: &Path) -> FsResult<PathBuf> {
    let meta = std::fs::symlink_metadata(file)?;
    if meta.len() > lnk::MAX_LNK_SIZE {
        return Err(FsError::Denied("shortcut is too large".into()));
    }
    let bytes = std::fs::read(file)?;
    match lnk::parse(&bytes) {
        Ok(LnkTarget::Absolute(p)) => Ok(p),
        Ok(LnkTarget::Relative(rel)) => {
            let base = file.parent().unwrap_or(Path::new(""));
            Ok(rel.split('\\').fold(base.to_path_buf(), |p, c| match c {
                "" | "." => p,
                ".." => p.parent().map(Path::to_path_buf).unwrap_or(p),
                c => p.join(c),
            }))
        }
        Err(e) => Err(FsError::Denied(e.to_string())),
    }
}

/// Whether a shortcut's target is, by its text alone, in one of the user's folders. Checked
/// before anything touches the target: opening `\\host\share` would send the service's
/// Windows credentials to that host, and `\\.\pipe` is no folder at all.
fn shortcut_inside(table: &MountTable, target: &Path) -> bool {
    plain_target(&target.to_string_lossy()) && table.map_real(target, None).is_some()
}

/// A target whose text can be compared with the folders': no device or verbatim prefix, and
/// no `.` or `..` (`D:\pub\..\Windows` starts with `D:\pub` but is not in it).
fn plain_target(text: &str) -> bool {
    let device = [r"\\?\", r"\\.\", "//"].iter().any(|p| text.starts_with(p));
    !device && !text.split(['\\', '/']).any(|c| c == "." || c == "..")
}

/// Builds the real path of `rel` below `root`, replacing every `.lnk` shortcut on the way by
/// its target. The last component is replaced only when `follow_last`. A shortcut that leads
/// out of `table`'s folders is refused before its target is touched. Symbolic links and
/// junctions are left to Windows; the caller checks where the result really is.
fn walk(root: &Path, rel: &[String], follow_last: bool, table: &MountTable) -> FsResult<PathBuf> {
    let mut cur = root.to_path_buf();
    let mut depth = 0;
    for (i, name) in rel.iter().enumerate() {
        if !vfs::valid_local_name(name) {
            return Err(FsError::InvalidName);
        }
        let mut next = cur.join(name);
        let last = i + 1 == rel.len();
        if (!last || follow_last) && is_lnk(name) {
            while next
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_lnk)
                && std::fs::symlink_metadata(&next).is_ok_and(|m| m.is_file())
            {
                depth += 1;
                if depth > MAX_LNK_DEPTH {
                    return Err(FsError::Denied("too many nested shortcuts".into()));
                }
                next = lnk_target(&next)?;
                if !shortcut_inside(table, &next) {
                    return Err(FsError::Denied(
                        "the link leads outside your folders".into(),
                    ));
                }
            }
        }
        cur = next;
    }
    Ok(cur)
}

/// Where an opened entry really is.
pub struct Placed {
    pub mount: Arc<MountPoint>,
    /// Virtual path of the entry as the user can reach it.
    pub vparts: Vec<String>,
}

/// How an entry looks to SFTP.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Link,
}

pub fn file_attrs(meta: &Metadata, kind: Kind) -> FileAttributes {
    let secs = |t: io::Result<SystemTime>| {
        t.ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
    };
    let mode = match kind {
        Kind::Dir => 0o040_755,
        Kind::Link => 0o120_777,
        Kind::File if meta.permissions().readonly() => 0o100_444,
        Kind::File => 0o100_644,
    };
    FileAttributes {
        size: Some(if kind == Kind::File { meta.len() } else { 0 }),
        permissions: Some(mode),
        mtime: secs(meta.modified()),
        atime: secs(meta.accessed()),
        ..Default::default()
    }
}

/// A folder that exists only because a mount sits below it.
pub fn synthetic_dir_attrs() -> FileAttributes {
    FileAttributes {
        size: Some(0),
        permissions: Some(0o040_555),
        ..Default::default()
    }
}

fn kind_of(meta: &Metadata, name: &str) -> Kind {
    if meta.is_symlink() || (meta.is_file() && is_lnk(name)) {
        Kind::Link
    } else if meta.is_dir() {
        Kind::Dir
    } else {
        Kind::File
    }
}

/// What a path names in the user's tree.
pub enum Located {
    /// A folder above a mount point with nothing on disk behind it.
    Synthetic,
    /// Inside a mount: its real path (shortcuts already replaced).
    Real {
        mount: Arc<MountPoint>,
        real: PathBuf,
    },
}

pub struct Entry {
    pub name: String,
    pub attrs: FileAttributes,
}

/// One session's view of the files. Rebuilds its mount table when an administrator changes
/// accounts or shares, so changes reach sessions that are already connected.
pub struct UserFs {
    state: Arc<State>,
    user: String,
    generation: u64,
    table: Arc<MountTable>,
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> FsResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| FsError::Failure(e.to_string()))
}

impl UserFs {
    pub async fn new(state: Arc<State>, user: String) -> FsResult<Self> {
        let generation = state.fs_generation();
        let table = Self::build(&state, &user).await?;
        Ok(Self {
            state,
            user,
            generation,
            table,
        })
    }

    async fn build(state: &Arc<State>, user: &str) -> FsResult<Arc<MountTable>> {
        let users = state.users();
        let shares = state.shares();
        let Some(u) = users.get(user).cloned() else {
            return Err(FsError::Denied("account no longer exists".into()));
        };
        let state = state.clone();
        blocking(move || Arc::new(MountTable::build(&u, &shares, &state.quota))).await
    }

    /// The current mount table, rebuilt first if accounts or shares changed.
    pub async fn table(&mut self) -> FsResult<Arc<MountTable>> {
        let now = self.state.fs_generation();
        if now != self.generation {
            self.table = Self::build(&self.state, &self.user).await?;
            self.generation = now;
        }
        Ok(self.table.clone())
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    /// The remote share holding `parts`, if it is on one: its mount, connection pool, and
    /// the path on that server.
    pub async fn remote(
        &mut self,
        parts: &[String],
    ) -> FsResult<Option<(Arc<mounts::MountPoint>, crate::remote::Pool, String)>> {
        let table = self.table().await?;
        let Some((mount, rel)) = table.locate(parts) else {
            return Ok(None);
        };
        let Some(r) = &mount.remote else {
            return Ok(None);
        };
        let share = mount.share.clone().unwrap_or_default();
        let pool = self.state.remotes.pool(&share, &r.kind, &r.fingerprint)?;
        let path = crate::remote::join(&r.base, &rel);
        Ok(Some((mount, pool, path)))
    }

    /// Finds `parts` in the tree. `follow_last` replaces a final `.lnk` by its target.
    pub async fn locate(&mut self, parts: &[String], follow_last: bool) -> FsResult<Located> {
        let table = self.table().await?;
        let Some((mount, rel)) = table.locate(parts) else {
            return Err(FsError::NotFound);
        };
        let root = mount.root().map_err(FsError::Failure)?.to_path_buf();
        let above = table.is_above_mount(parts);
        let real = blocking(move || -> FsResult<Option<PathBuf>> {
            let real = walk(&root, &rel, follow_last, &table)?;
            Ok((!above || std::fs::symlink_metadata(&real).is_ok()).then_some(real))
        })
        .await??;
        Ok(match real {
            Some(real) => Located::Real { mount, real },
            None => Located::Synthetic,
        })
    }

    /// Maps a real path that was opened to where it is in this user's tree. A link that leads
    /// out of every mount is refused here.
    pub fn place(&self, real: &Path, prefer: Option<&MountPoint>) -> FsResult<Placed> {
        let (mount, rel) = self
            .table
            .map_real(real, prefer)
            .ok_or_else(|| FsError::Denied("the link leads outside your folders".into()))?;
        let mut vparts = mount.vparts.clone();
        vparts.extend(rel);
        Ok(Placed { mount, vparts })
    }

    /// Opens `real` following links, and returns the handle, its metadata and where it is.
    pub async fn open_followed(
        &mut self,
        real: PathBuf,
        prefer: Option<&MountPoint>,
    ) -> FsResult<(File, Metadata, Placed)> {
        let (file, meta, final_path) = blocking(move || -> io::Result<_> {
            let file = win::open_meta(&real, true)?;
            let meta = file.metadata()?;
            let final_path = win::final_path(&file, &real)?;
            Ok((file, meta, final_path))
        })
        .await??;
        let placed = self.place(&final_path, prefer)?;
        Ok((file, meta, placed))
    }

    /// Where the entry itself (not a link's target) is, and its metadata.
    pub async fn open_entry(
        &mut self,
        real: PathBuf,
        prefer: Option<&MountPoint>,
    ) -> FsResult<(Metadata, Placed, Kind)> {
        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (meta, final_path) = blocking(move || -> io::Result<_> {
            let file = win::open_meta(&real, false)?;
            Ok((file.metadata()?, win::final_path(&file, &real)?))
        })
        .await??;
        let placed = self.place(&final_path, prefer)?;
        let kind = kind_of(&meta, &name);
        Ok((meta, placed, kind))
    }

    /// Lists a real folder: links are reported as links and not resolved.
    pub async fn list(&mut self, real: PathBuf) -> FsResult<Vec<Entry>> {
        Ok(blocking(move || -> io::Result<Vec<Entry>> {
            let mut out = Vec::new();
            for entry in std::fs::read_dir(&real)? {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let Ok(meta) = entry.path().symlink_metadata() else {
                    continue;
                };
                let kind = kind_of(&meta, &name);
                out.push(Entry {
                    attrs: file_attrs(&meta, kind),
                    name,
                });
            }
            Ok(out)
        })
        .await??)
    }

    /// Opens a file for reading or writing. Checks the mount the path is in before touching
    /// anything, then the mount the file really is in (after links) before handing it out.
    pub async fn open_file(
        &mut self,
        real: PathBuf,
        opts: OpenSpec,
        source: &MountPoint,
    ) -> FsResult<(Arc<File>, Metadata, Placed)> {
        if !source.perm.read && opts.read || !source.perm.write && opts.writes() {
            return Err(FsError::denied());
        }
        let (existed, dangling) = {
            let r = real.clone();
            blocking(move || {
                let entry = r.symlink_metadata().is_ok();
                (entry, entry && r.metadata().is_err())
            })
            .await?
        };
        // A link whose target is gone: creating the file would put it wherever the link
        // points, before the check below could see where that is.
        if dangling {
            return Err(FsError::NotFound);
        }
        if !existed && opts.create {
            // Creating through a folder link: the folder must be one of the user's.
            let parent = real
                .parent()
                .map(Path::to_path_buf)
                .ok_or(FsError::NotFound)?;
            let (_, meta, placed) = self.open_followed(parent, Some(source)).await?;
            if !meta.is_dir() {
                return Err(FsError::NotFound);
            }
            if !placed.mount.perm.write {
                return Err(FsError::denied());
            }
        }
        let path = real.clone();
        let (file, meta, final_path) = blocking(move || -> io::Result<_> {
            let mut o = OpenOptions::new();
            o.read(opts.read || !opts.writes())
                .write(opts.writes() && !opts.append)
                .append(opts.append);
            if opts.create {
                if opts.exclusive {
                    o.create_new(true);
                } else {
                    o.create(true);
                }
            }
            win::share_all(&mut o);
            let file = o.open(&path)?;
            let meta = file.metadata()?;
            let final_path = win::final_path(&file, &path)?;
            Ok((file, meta, final_path))
        })
        .await??;
        let created = !existed;
        let undo = |file: File| async move {
            drop(file);
            if created {
                let _ = tokio::fs::remove_file(&real).await;
            }
        };
        if meta.is_dir() {
            undo(file).await;
            return Err(FsError::Failure("is a folder".into()));
        }
        let placed = match self.place(&final_path, Some(source)) {
            Ok(p) => p,
            Err(e) => {
                undo(file).await;
                return Err(e);
            }
        };
        let perm = placed.mount.perm;
        if opts.read && !perm.read || opts.writes() && !perm.write {
            undo(file).await;
            return Err(FsError::denied());
        }
        let meta = if opts.truncate && meta.len() > 0 {
            let file2 = file.try_clone()?;
            blocking(move || file2.set_len(0)).await??;
            if let Some(u) = &placed.mount.usage {
                u.sub(meta.len());
            }
            file.metadata()?
        } else {
            meta
        };
        Ok((Arc::new(file), meta, placed))
    }

    /// Deletes an entry (a link itself, never its target). `dir` selects rmdir semantics.
    pub async fn delete(
        &mut self,
        real: PathBuf,
        dir: bool,
        source: &MountPoint,
    ) -> FsResult<Placed> {
        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let entry = real.clone();
        let (file, meta, final_path) = blocking(move || -> io::Result<_> {
            let file = win::open_for_delete(&real)?;
            let meta = file.metadata()?;
            let final_path = win::final_path(&file, &real)?;
            Ok((file, meta, final_path))
        })
        .await??;
        let placed = self.place(&final_path, Some(source))?;
        if !placed.mount.perm.delete {
            return Err(FsError::denied());
        }
        // A link (to a file or a folder, or a shortcut) may go by remove or rmdir; either way
        // only the link goes. A real folder needs rmdir, a file remove.
        let link = kind_of(&meta, &name) == Kind::Link;
        if !link && dir != meta.is_dir() {
            return Err(FsError::Failure(if dir {
                "not a folder".into()
            } else {
                "is a folder".into()
            }));
        }
        let size = if meta.is_file() && !meta.is_symlink() {
            meta.len()
        } else {
            0
        };
        blocking(move || win::delete_by_handle(&file, &entry)).await??;
        if let Some(u) = &placed.mount.usage {
            u.sub(size);
        }
        Ok(placed)
    }

    /// Renames inside one mount; moving between mounts is refused.
    pub async fn rename(
        &mut self,
        from: PathBuf,
        to: PathBuf,
        from_mount: &MountPoint,
        to_mount: &MountPoint,
    ) -> FsResult<(Placed, Placed)> {
        let (_, src, _) = self.open_entry(from.clone(), Some(from_mount)).await?;
        // Users make links only where a share allows it, so only there is a folder searched.
        if self
            .relative_link_inside(from.clone(), src.mount.allow_symlink_create)
            .await?
        {
            return Err(FsError::Failure(
                "a relative link, or a folder holding one, cannot be moved; make the link again"
                    .into(),
            ));
        }
        let to_parent = to
            .parent()
            .map(Path::to_path_buf)
            .ok_or(FsError::NotFound)?;
        let (_, meta, dst_parent) = self
            .open_followed(to_parent.clone(), Some(to_mount))
            .await?;
        if !meta.is_dir() {
            return Err(FsError::NotFound);
        }
        if src.mount.key != dst_parent.mount.key {
            return Err(FsError::Failure("cannot move between folders".into()));
        }
        let perm = src.mount.perm;
        if !(perm.delete && perm.write) {
            return Err(FsError::denied());
        }
        let name = to
            .file_name()
            .map(|n| n.to_owned())
            .ok_or(FsError::NotFound)?;
        let target = to_parent.join(name);
        blocking(move || win::rename_no_replace(&from, &target))
            .await?
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists || e.raw_os_error() == Some(183) {
                    FsError::Failure("target already exists".into())
                } else {
                    FsError::Io(e)
                }
            })?;
        let mut dst = dst_parent;
        dst.vparts
            .push(to.file_name().unwrap().to_string_lossy().into_owned());
        Ok((src, dst))
    }

    /// Creates a folder; the parent (after links) must be in a mount that allows it.
    pub async fn mkdir(&mut self, real: PathBuf, source: &MountPoint) -> FsResult<Placed> {
        let parent = real
            .parent()
            .map(Path::to_path_buf)
            .ok_or(FsError::NotFound)?;
        let name = real
            .file_name()
            .map(|n| n.to_owned())
            .ok_or(FsError::NotFound)?;
        let (_, meta, mut placed) = self.open_followed(parent.clone(), Some(source)).await?;
        if !meta.is_dir() {
            return Err(FsError::NotFound);
        }
        if !placed.mount.perm.mkdir {
            return Err(FsError::denied());
        }
        placed.vparts.push(name.to_string_lossy().into_owned());
        blocking(move || std::fs::create_dir(parent.join(name))).await??;
        Ok(placed)
    }

    /// Creates a symbolic link at `link_rel` to `target_rel`, both in `mount`. Both must be
    /// reached straight from the mount's root, with no link on the way, so the link means what
    /// the user sees. The target is written as an absolute path: a relative one would point
    /// somewhere else once the link, or a folder holding it, is moved.
    pub async fn symlink(
        &mut self,
        mount: &MountPoint,
        link_rel: &[String],
        target_rel: &[String],
    ) -> FsResult<()> {
        if !mount.allow_symlink_create {
            return Err(FsError::Denied(
                "creating links is not allowed in this folder".into(),
            ));
        }
        if !mount.perm.write {
            return Err(FsError::denied());
        }
        let (Some((name, parent_rel)), false) = (link_rel.split_last(), target_rel.is_empty())
        else {
            return Err(FsError::InvalidName);
        };
        if !link_rel
            .iter()
            .chain(target_rel)
            .all(|n| vfs::valid_local_name(n))
        {
            return Err(FsError::InvalidName);
        }
        let root = mount.root().map_err(FsError::Failure)?.to_path_buf();
        let below = |rel: &[String]| rel.iter().fold(root.clone(), |p, n| p.join(n));
        let (_, parent_meta, parent) = self.open_followed(below(parent_rel), Some(mount)).await?;
        if !parent_meta.is_dir() {
            return Err(FsError::NotFound);
        }
        let target_real = below(target_rel);
        let (_, target_meta, target) = self.open_followed(target_real.clone(), Some(mount)).await?;
        let straight = |placed: &Placed, rel: &[String]| {
            placed.mount.key == mount.key
                && placed.vparts.len() == mount.vparts.len() + rel.len()
                && placed.vparts[mount.vparts.len()..]
                    .iter()
                    .zip(rel)
                    .all(|(a, b)| a.to_lowercase() == b.to_lowercase())
        };
        if !straight(&parent, parent_rel) || !straight(&target, target_rel) {
            return Err(FsError::Denied(
                "a link cannot be made through or to another link".into(),
            ));
        }
        let link = below(parent_rel).join(name);
        let target = plain(&target_real);
        let dir = target_meta.is_dir();
        blocking(move || create_symlink(&target, &link, dir)).await??;
        Ok(())
    }

    /// Whether `real`, the entry itself (not where it leads), is a symbolic link whose target is
    /// written relative to it, or with `deep`, a folder holding one. Daemun 0.1.0 made such
    /// links; moving one would change where it points.
    pub async fn relative_link_inside(&self, real: PathBuf, deep: bool) -> FsResult<bool> {
        blocking(move || has_relative_link(&real, deep)).await
    }
}

/// `real` without the `\\?\` prefix that canonical paths carry, as a link target is shown.
fn plain(real: &Path) -> PathBuf {
    let text = real.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        real.to_path_buf()
    }
}

/// Looks at `real` and, with `deep` and when it is a real folder, everything below it (links
/// are not followed). Stops at the first relative symbolic link.
fn has_relative_link(real: &Path, deep: bool) -> bool {
    let Ok(meta) = real.symlink_metadata() else {
        return false;
    };
    if meta.is_symlink() {
        return std::fs::read_link(real).is_ok_and(|t| t.is_relative());
    }
    deep && meta.is_dir()
        && std::fs::read_dir(real).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|e| has_relative_link(&e.path(), true))
        })
}

#[cfg(windows)]
fn create_symlink(target: &Path, link: &Path, dir: bool) -> io::Result<()> {
    if dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

#[cfg(not(windows))]
fn create_symlink(target: &Path, link: &Path, _dir: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// What an SFTP open asks for.
#[derive(Clone, Copy, Default)]
pub struct OpenSpec {
    pub read: bool,
    pub write: bool,
    pub append: bool,
    pub create: bool,
    pub truncate: bool,
    pub exclusive: bool,
}

impl OpenSpec {
    pub fn writes(&self) -> bool {
        self.write || self.append || self.create || self.truncate
    }
}

/// Sets a file's size and times through a handle, keeping the quota in step.
pub async fn set_attrs(
    file: Arc<File>,
    a: &FileAttributes,
    usage: Option<Arc<quota::Usage>>,
) -> FsResult<()> {
    let (size, mtime, atime) = (a.size, a.mtime, a.atime);
    blocking(move || -> FsResult<()> {
        if let Some(size) = size {
            let old = file.metadata()?.len();
            if size > old {
                if let Some(u) = &usage
                    && !u.try_add(size - old)
                {
                    return Err(FsError::QuotaExceeded);
                }
            } else if let Some(u) = &usage {
                u.sub(old - size);
            }
            file.set_len(size)?;
        }
        if let Some(mtime) = mtime {
            let mut times = std::fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + Duration::from_secs(mtime.into()));
            if let Some(atime) = atime {
                times = times.set_accessed(UNIX_EPOCH + Duration::from_secs(atime.into()));
            }
            file.set_times(times)?;
        }
        Ok(())
    })
    .await?
}

/// Reads at an offset without moving a shared cursor.
pub async fn read_at(file: Arc<File>, offset: u64, len: usize) -> FsResult<Vec<u8>> {
    blocking(move || -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        let mut filled = 0;
        while filled < len {
            let n = pread(&file, &mut buf[filled..], offset + filled as u64)?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    })
    .await?
    .map_err(FsError::Io)
}

pub async fn write_at(file: Arc<File>, offset: u64, data: Vec<u8>) -> FsResult<()> {
    blocking(move || -> io::Result<()> {
        let mut done = 0;
        while done < data.len() {
            done += pwrite(&file, &data[done..], offset + done as u64)?;
        }
        Ok(())
    })
    .await?
    .map_err(FsError::Io)
}

#[cfg(windows)]
fn pread(f: &File, buf: &mut [u8], off: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, buf, off)
}
#[cfg(windows)]
fn pwrite(f: &File, buf: &[u8], off: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(f, buf, off)
}
#[cfg(not(windows))]
fn pread(f: &File, buf: &mut [u8], off: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, buf, off)
}
#[cfg(not(windows))]
fn pwrite(f: &File, buf: &[u8], off: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(f, buf, off)
}

#[cfg(test)]
mod tests {
    use super::{is_lnk, plain_target};

    #[test]
    fn hangul_names_are_not_shortcuts_and_do_not_panic() {
        for name in ["문서", "보고서", "가나다", "공용x", "a문서"] {
            assert!(!is_lnk(name), "{name}");
        }
        assert!(is_lnk("보고서.lnk"));
        assert!(is_lnk("공지.LNK"));
        assert!(!is_lnk(".lnk"));
    }

    #[test]
    fn shortcut_targets_are_judged_by_their_text() {
        assert!(plain_target(r"D:\pub\notice.txt"));
        assert!(plain_target(r"\\nas\in\x"));
        for bad in [
            r"D:\pub\..\Windows\x.dll",
            r"D:\pub\.\x",
            r"\\.\pipe\daemun-ctl",
            r"\\?\GLOBALROOT\Device\x",
            "//./pipe/x",
            "D:/pub/../x",
        ] {
            assert!(!plain_target(bad), "{bad}");
        }
    }
}
