//! The SFTP subsystem. Paths go through the user's mount table ([`UserFs`]); nothing here
//! touches the disk directly (docs/DESIGN.md §8.5, §16).

use std::collections::HashMap;
use std::fs::File as StdFile;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use daemun_core::vfs;
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status,
    StatusCode, Version,
};
use russh_sftp::server::StatusReply;

use crate::fs::mounts::MountPoint;
use crate::fs::{self, FsError, Located, OpenSpec, UserFs};
use crate::remote::{Pool, RemoteFile, WriteOpen};
use crate::sessions::SessionEntry;

const MAX_HANDLES: usize = 256;
const MAX_READ: u32 = 256 * 1024;
const READDIR_BATCH: usize = 128;

enum OpenHandle {
    File {
        file: Arc<StdFile>,
        /// The mount the file really is in; the handle dies with it.
        mount_key: String,
        /// Opened for appending: every write lands at the end, whatever offset it names.
        append: bool,
    },
    Dir {
        entries: Vec<File>,
    },
    /// A file on a remote share (§16.6, §16.7).
    Remote {
        file: RemoteFile,
        mount_key: String,
        vpath: String,
        wrote: bool,
    },
}

pub struct SftpHandler {
    fs: UserFs,
    peer: SocketAddr,
    handles: HashMap<Vec<u8>, OpenHandle>,
    next_handle: u64,
    /// Byte counters shown in the console.
    session: Option<Arc<SessionEntry>>,
}

type Reply<T> = Result<T, StatusReply>;

fn io_err(e: io::Error) -> StatusReply {
    let code = match e.kind() {
        io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    };
    code.with_message(e.to_string())
}

fn fs_err(e: FsError) -> StatusReply {
    match e {
        FsError::Io(e) => io_err(e),
        FsError::NotFound => StatusCode::NoSuchFile.with_message(e.to_string()),
        FsError::Denied(_) | FsError::InvalidName => {
            StatusCode::PermissionDenied.with_message(e.to_string())
        }
        FsError::Exists | FsError::QuotaExceeded | FsError::Failure(_) => {
            StatusCode::Failure.with_message(e.to_string())
        }
    }
}

fn denied() -> StatusReply {
    fs_err(FsError::denied())
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

fn parts(path: &SftpString) -> Reply<Vec<String>> {
    vfs::split(path.as_bytes()).map_err(|_| fs_err(FsError::InvalidName))
}

impl SftpHandler {
    pub fn new(fs: UserFs, peer: SocketAddr, session: Option<Arc<SessionEntry>>) -> Self {
        Self {
            fs,
            peer,
            handles: HashMap::new(),
            next_handle: 0,
            session,
        }
    }

    fn audit(&self, op: &str, path: &str, share: &str) {
        tracing::info!(target: "audit", user = %self.fs.user(), peer = %self.peer, op, path, share);
    }

    fn insert(&mut self, h: OpenHandle) -> Reply<SftpHandle> {
        if self.handles.len() >= MAX_HANDLES {
            return Err(StatusCode::Failure.with_message("too many open handles"));
        }
        self.next_handle += 1;
        let key = format!("h{}", self.next_handle).into_bytes();
        self.handles.insert(key.clone(), h);
        Ok(key.into())
    }

    /// The open file behind a handle, after checking its mount still exists.
    async fn file(
        &mut self,
        handle: &SftpHandle,
    ) -> Reply<(Arc<StdFile>, Arc<fs::mounts::MountPoint>)> {
        let Some(OpenHandle::File {
            file, mount_key, ..
        }) = self.handles.get(handle.as_bytes())
        else {
            return Err(StatusCode::Failure.with_message("invalid handle"));
        };
        let (file, key) = (file.clone(), mount_key.clone());
        let table = self.fs.table().await.map_err(fs_err)?;
        match table.by_key(&key) {
            Some(m) => Ok((file, m)),
            None => {
                self.handles.remove(handle.as_bytes());
                Err(StatusCode::Failure.with_message("the folder was removed or changed"))
            }
        }
    }

    /// Refuses changes to mount points and the folders above them.
    async fn not_reserved(&mut self, parts: &[String]) -> Reply<()> {
        let table = self.fs.table().await.map_err(fs_err)?;
        if parts.is_empty() || table.is_reserved(parts) {
            Err(denied())
        } else {
            Ok(())
        }
    }

    /// The remote share holding `parts`, if any.
    async fn remote(&mut self, parts: &[String]) -> Reply<Option<(Arc<MountPoint>, Pool, String)>> {
        self.fs.remote(parts).await.map_err(fs_err)
    }

    /// The mount of a remote file handle, after checking it still exists; `None` for a
    /// handle that is not remote.
    async fn remote_mount(&mut self, handle: &SftpHandle) -> Reply<Option<Arc<MountPoint>>> {
        let key = match self.handles.get(handle.as_bytes()) {
            Some(OpenHandle::Remote { mount_key, .. }) => mount_key.clone(),
            _ => return Ok(None),
        };
        let table = self.fs.table().await.map_err(fs_err)?;
        match table.by_key(&key) {
            Some(m) => Ok(Some(m)),
            None => {
                self.handles.remove(handle.as_bytes());
                Err(StatusCode::Failure.with_message("the folder was removed or changed"))
            }
        }
    }

    fn remote_file(&mut self, handle: &SftpHandle) -> Reply<&mut RemoteFile> {
        match self.handles.get_mut(handle.as_bytes()) {
            Some(OpenHandle::Remote { file, .. }) => Ok(file),
            _ => Err(StatusCode::Failure.with_message("invalid handle")),
        }
    }

    async fn real(
        &mut self,
        parts: &[String],
        follow_last: bool,
    ) -> Reply<(Arc<fs::mounts::MountPoint>, std::path::PathBuf)> {
        match self.fs.locate(parts, follow_last).await.map_err(fs_err)? {
            Located::Real { mount, real } => Ok((mount, real)),
            Located::Synthetic => Err(denied()),
        }
    }
}

impl russh_sftp::server::Handler for SftpHandler {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported.into()
    }

    async fn init(&mut self, _version: u32, _ext: HashMap<String, String>) -> Reply<Version> {
        Ok(Version::new())
    }

    /// Resolves links, so `cd link` lands where the link points. Paths that do not exist
    /// (yet) are returned in normal form.
    async fn realpath(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        let parts = parts(&path)?;
        let mut virt = vfs::join(&parts);
        if let Ok(Located::Real { real, mount }) = self.fs.locate(&parts, true).await
            && let Ok((_, _, placed)) = self.fs.open_followed(real, Some(&mount)).await
        {
            virt = vfs::join(&placed.vparts);
        }
        Ok(Name {
            id,
            files: vec![File::dummy(virt)],
        })
    }

    async fn open(
        &mut self,
        id: u32,
        path: SftpString,
        flags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Reply<Handle> {
        let parts = parts(&path)?;
        let spec = OpenSpec {
            read: flags.contains(OpenFlags::READ),
            write: flags.contains(OpenFlags::WRITE),
            append: flags.contains(OpenFlags::APPEND),
            create: flags.contains(OpenFlags::CREATE),
            truncate: flags.contains(OpenFlags::TRUNCATE),
            exclusive: flags.contains(OpenFlags::EXCLUDE),
        };
        if spec.writes() {
            self.not_reserved(&parts).await?;
        }
        if let Some((mount, pool, rpath)) = self.remote(&parts).await? {
            if spec.read && !mount.perm.read || spec.writes() && !mount.perm.write {
                return Err(denied());
            }
            let how = WriteOpen {
                read: spec.read,
                write: spec.writes(),
                append: spec.append,
                create: spec.create,
                truncate: spec.truncate,
                exclusive: spec.exclusive,
            };
            let file = pool.open(&rpath, how).await.map_err(fs_err)?;
            let vpath = vfs::join(&parts);
            if spec.writes() {
                self.audit("open-write", &vpath, mount.label());
            }
            let handle = self.insert(OpenHandle::Remote {
                file,
                mount_key: mount.key.clone(),
                vpath,
                wrote: false,
            })?;
            return Ok(Handle { id, handle });
        }
        let (mount, real) = self.real(&parts, true).await?;
        let (file, _, placed) = self
            .fs
            .open_file(real, spec, &mount)
            .await
            .map_err(fs_err)?;
        let vpath = vfs::join(&placed.vparts);
        if spec.writes() {
            self.audit("open-write", &vpath, placed.mount.label());
        }
        let handle = self.insert(OpenHandle::File {
            file,
            mount_key: placed.mount.key.clone(),
            append: spec.append,
        })?;
        Ok(Handle { id, handle })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Reply<Status> {
        match self.handles.remove(handle.as_bytes()) {
            Some(OpenHandle::Remote {
                file, vpath, wrote, ..
            }) => {
                // An upload is only done once the remote server says so.
                file.close().await.map_err(|e| {
                    if wrote {
                        tracing::warn!(user = %self.fs.user(), path = %vpath, error = %e, "remote upload failed at close");
                    }
                    fs_err(e)
                })?;
                Ok(ok(id))
            }
            Some(_) => Ok(ok(id)),
            None => Err(StatusCode::Failure.with_message("invalid handle")),
        }
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Reply<Data> {
        if let Some(mount) = self.remote_mount(&handle).await? {
            if !mount.perm.read {
                return Err(denied());
            }
            let data = self
                .remote_file(&handle)?
                .read(offset, len.min(MAX_READ))
                .await
                .map_err(fs_err)?;
            if data.is_empty() {
                return Err(StatusCode::Eof.into());
            }
            if let Some(s) = &self.session {
                s.sent.fetch_add(data.len() as u64, Ordering::Relaxed);
            }
            return Ok(Data { id, data });
        }
        let (file, mount) = self.file(&handle).await?;
        if !mount.perm.read {
            return Err(denied());
        }
        let data = fs::read_at(file, offset, len.min(MAX_READ) as usize)
            .await
            .map_err(fs_err)?;
        if data.is_empty() {
            return Err(StatusCode::Eof.into());
        }
        if let Some(s) = &self.session {
            s.sent.fetch_add(data.len() as u64, Ordering::Relaxed);
        }
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Reply<Status> {
        if let Some(mount) = self.remote_mount(&handle).await? {
            if !mount.perm.write {
                return Err(denied());
            }
            let len = data.len() as u64;
            self.remote_file(&handle)?
                .write(offset, data)
                .await
                .map_err(fs_err)?;
            if let Some(OpenHandle::Remote { wrote, .. }) = self.handles.get_mut(handle.as_bytes())
            {
                *wrote = true;
            }
            if let Some(s) = &self.session {
                s.received.fetch_add(len, Ordering::Relaxed);
            }
            return Ok(ok(id));
        }
        let (file, mount) = self.file(&handle).await?;
        if !mount.perm.write {
            return Err(denied());
        }
        let len = data.len() as u64;
        let Some(&OpenHandle::File { append, .. }) = self.handles.get(handle.as_bytes()) else {
            return Err(StatusCode::Failure.with_message("invalid handle"));
        };
        // Growth is charged from the file's length now, not a size this handle remembers:
        // another handle may have cut the file, and an append handle ignores the offset.
        let before = file.metadata().map_err(|e| fs_err(e.into()))?.len();
        let end = if append { before } else { offset }.saturating_add(len);
        let grow = end.saturating_sub(before);
        if let Some(u) = &mount.usage
            && !u.try_add(grow)
        {
            return Err(fs_err(FsError::QuotaExceeded));
        }
        let written = fs::write_at(file.clone(), offset, data).await;
        if let Some(u) = &mount.usage {
            // Give back what the file did not grow by (all of it, on failure).
            let after = file.metadata().map_or(before, |m| m.len());
            u.sub(grow.saturating_sub(after.saturating_sub(before)));
        }
        written.map_err(fs_err)?;
        if let Some(s) = &self.session {
            s.received.fetch_add(len, Ordering::Relaxed);
        }
        Ok(ok(id))
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        let parts = parts(&path)?;
        if let Some(attrs) = self.remote_stat(&parts).await? {
            return Ok(Attrs { id, attrs });
        }
        let attrs = match self.fs.locate(&parts, true).await.map_err(fs_err)? {
            Located::Synthetic => fs::synthetic_dir_attrs(),
            Located::Real { real, mount } => {
                let (_, meta, placed) = self
                    .fs
                    .open_followed(real, Some(&mount))
                    .await
                    .map_err(fs_err)?;
                if !placed.mount.perm.read {
                    return Err(denied());
                }
                let kind = if meta.is_dir() {
                    fs::Kind::Dir
                } else {
                    fs::Kind::File
                };
                fs::file_attrs(&meta, kind)
            }
        };
        Ok(Attrs { id, attrs })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        let parts = parts(&path)?;
        if let Some(attrs) = self.remote_stat(&parts).await? {
            return Ok(Attrs { id, attrs });
        }
        let attrs = match self.fs.locate(&parts, false).await.map_err(fs_err)? {
            Located::Synthetic => fs::synthetic_dir_attrs(),
            Located::Real { real, mount } => {
                let (meta, placed, kind) = self
                    .fs
                    .open_entry(real, Some(&mount))
                    .await
                    .map_err(fs_err)?;
                if !placed.mount.perm.read {
                    return Err(denied());
                }
                fs::file_attrs(&meta, kind)
            }
        };
        Ok(Attrs { id, attrs })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Reply<Attrs> {
        if self.remote_mount(&handle).await?.is_some() {
            let attrs = self.remote_file(&handle)?.fstat().await.map_err(fs_err)?;
            return Ok(Attrs { id, attrs });
        }
        let (file, _) = self.file(&handle).await?;
        let meta = file.metadata().map_err(io_err)?;
        Ok(Attrs {
            id,
            attrs: fs::file_attrs(&meta, fs::Kind::File),
        })
    }

    async fn setstat(&mut self, id: u32, path: SftpString, a: FileAttributes) -> Reply<Status> {
        if a.size.is_none() && a.mtime.is_none() {
            return Ok(ok(id)); // permissions/owner have no Windows equivalent: accept and ignore
        }
        let parts = parts(&path)?;
        if let Some((mount, pool, rpath)) = self.remote(&parts).await? {
            if !mount.perm.write {
                return Err(denied());
            }
            if parts.len() == mount.vparts.len() {
                return Ok(ok(id)); // the mount point itself
            }
            pool.set_attrs(&rpath, &a).await.map_err(fs_err)?;
            return Ok(ok(id));
        }
        let (mount, real) = self.real(&parts, true).await?;
        let (_, meta, _) = self
            .fs
            .open_followed(real.clone(), Some(&mount))
            .await
            .map_err(fs_err)?;
        if meta.is_dir() {
            return Ok(ok(id)); // folder times are not worth failing a transfer over
        }
        let spec = OpenSpec {
            write: true,
            ..Default::default()
        };
        let (file, _, placed) = self
            .fs
            .open_file(real, spec, &mount)
            .await
            .map_err(fs_err)?;
        fs::set_attrs(file, &a, placed.mount.usage.clone())
            .await
            .map_err(fs_err)?;
        Ok(ok(id))
    }

    async fn fsetstat(&mut self, id: u32, handle: SftpHandle, a: FileAttributes) -> Reply<Status> {
        if let Some(mount) = self.remote_mount(&handle).await? {
            if !mount.perm.write {
                return Err(denied());
            }
            self.remote_file(&handle)?
                .set_attrs(&a)
                .await
                .map_err(fs_err)?;
            return Ok(ok(id));
        }
        let (file, mount) = self.file(&handle).await?;
        if !mount.perm.write {
            return Err(denied());
        }
        fs::set_attrs(file, &a, mount.usage.clone())
            .await
            .map_err(fs_err)?;
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Reply<Handle> {
        let parts = parts(&path)?;
        let table = self.fs.table().await.map_err(fs_err)?;
        let children = table.children(&parts);
        let hidden = |name: &str| {
            children
                .iter()
                .any(|c| c.to_lowercase() == name.to_lowercase())
        };
        let mut entries: Vec<File> = if let Some((mount, pool, rpath)) = self.remote(&parts).await?
        {
            if !mount.perm.read {
                return Err(denied());
            }
            pool.list(&rpath)
                .await
                .map_err(fs_err)?
                .into_iter()
                .filter(|e| !hidden(&e.name))
                .map(|e| entry(e.name, e.attrs))
                .collect()
        } else {
            match self.fs.locate(&parts, true).await.map_err(fs_err)? {
                Located::Synthetic => Vec::new(),
                Located::Real { real, mount } => {
                    let (_, meta, placed) = self
                        .fs
                        .open_followed(real.clone(), Some(&mount))
                        .await
                        .map_err(fs_err)?;
                    if !meta.is_dir() {
                        return Err(StatusCode::Failure.with_message("not a folder"));
                    }
                    if !placed.mount.perm.read {
                        return Err(denied());
                    }
                    self.fs
                        .list(real)
                        .await
                        .map_err(fs_err)?
                        .into_iter()
                        // A mount hides a real entry of the same name.
                        .filter(|e| !hidden(&e.name))
                        .map(|e| entry(e.name, e.attrs))
                        .collect()
                }
            }
        };
        entries.extend(
            children
                .into_iter()
                .map(|c| entry(c, fs::synthetic_dir_attrs())),
        );
        entries.reverse(); // popped from the end in readdir, keeping directory order
        let handle = self.insert(OpenHandle::Dir { entries })?;
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Reply<Name> {
        let Some(OpenHandle::Dir { entries }) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure.with_message("invalid handle"));
        };
        if entries.is_empty() {
            return Err(StatusCode::Eof.into());
        }
        let take = entries.len().min(READDIR_BATCH);
        let files = entries
            .split_off(entries.len() - take)
            .into_iter()
            .rev()
            .collect();
        Ok(Name { id, files })
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        self.delete(id, path, false).await
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        self.delete(id, path, true).await
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _attrs: FileAttributes) -> Reply<Status> {
        let parts = parts(&path)?;
        let table = self.fs.table().await.map_err(fs_err)?;
        if parts.is_empty() || table.is_reserved(&parts) {
            return Err(fs_err(FsError::Exists));
        }
        if let Some((mount, pool, rpath)) = self.remote(&parts).await? {
            if !mount.perm.mkdir {
                return Err(denied());
            }
            pool.mkdir(&rpath).await.map_err(fs_err)?;
            self.audit("mkdir", &vfs::join(&parts), mount.label());
            return Ok(ok(id));
        }
        let (mount, real) = self.real(&parts, false).await?;
        if !mount.perm.mkdir {
            return Err(denied());
        }
        let placed = self.fs.mkdir(real, &mount).await.map_err(fs_err)?;
        self.audit("mkdir", &vfs::join(&placed.vparts), placed.mount.label());
        Ok(ok(id))
    }

    async fn rename(&mut self, id: u32, from: SftpString, to: SftpString) -> Reply<Status> {
        let (from, to) = (parts(&from)?, parts(&to)?);
        self.not_reserved(&from).await?;
        self.not_reserved(&to).await?;
        let (rfrom, rto) = (self.remote(&from).await?, self.remote(&to).await?);
        match (rfrom, rto) {
            (None, None) => {}
            (Some((fm, pool, a)), Some((tm, _, b))) if fm.key == tm.key => {
                if !(fm.perm.delete && fm.perm.write) {
                    return Err(denied());
                }
                pool.rename(&a, &b).await.map_err(fs_err)?;
                self.audit(
                    "rename",
                    &format!("{} -> {}", vfs::join(&from), vfs::join(&to)),
                    fm.label(),
                );
                return Ok(ok(id));
            }
            _ => {
                return Err(StatusCode::OpUnsupported.with_message(
                    "moving between folders on different servers is not supported; copy instead",
                ));
            }
        }
        let (from_mount, from_real) = self.real(&from, false).await?;
        let (to_mount, to_real) = self.real(&to, false).await?;
        if !(from_mount.perm.delete && from_mount.perm.write) {
            return Err(denied());
        }
        let (src, dst) = self
            .fs
            .rename(from_real, to_real, &from_mount, &to_mount)
            .await
            .map_err(fs_err)?;
        self.audit(
            "rename",
            &format!("{} -> {}", vfs::join(&src.vparts), vfs::join(&dst.vparts)),
            src.mount.label(),
        );
        Ok(ok(id))
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        let parts = parts(&path)?;
        if self.remote(&parts).await?.is_some() {
            return Err(StatusCode::Failure.with_message("not a link"));
        }
        let (m, entry) = self.real(&parts, false).await?;
        let (_, _, kind) = self.fs.open_entry(entry, Some(&m)).await.map_err(fs_err)?;
        if kind != fs::Kind::Link {
            return Err(StatusCode::Failure.with_message("not a link"));
        }
        let (tm, target) = self.real(&parts, true).await?;
        let (_, _, placed) = self
            .fs
            .open_followed(target, Some(&tm))
            .await
            .map_err(fs_err)?;
        if !placed.mount.perm.read {
            return Err(denied());
        }
        Ok(Name {
            id,
            files: vec![File::dummy(vfs::join(&placed.vparts))],
        })
    }

    /// OpenSSH (and every client that follows it) sends the target first and the new link
    /// second, the reverse of the draft's naming.
    async fn symlink(
        &mut self,
        id: u32,
        targetpath: SftpString,
        linkpath: SftpString,
    ) -> Reply<Status> {
        let (target, link) = (parts(&targetpath)?, parts(&linkpath)?);
        self.not_reserved(&link).await?;
        if self.remote(&link).await?.is_some() || self.remote(&target).await?.is_some() {
            return Err(StatusCode::OpUnsupported
                .with_message("links cannot be made in a folder on another server"));
        }
        let table = self.fs.table().await.map_err(fs_err)?;
        let (Some((lm, lrel)), Some((tm, trel))) = (table.locate(&link), table.locate(&target))
        else {
            return Err(fs_err(FsError::NotFound));
        };
        if lm.key != tm.key {
            return Err(StatusCode::Failure.with_message("a link must stay inside its folder"));
        }
        self.fs.symlink(&lm, &lrel, &trel).await.map_err(fs_err)?;
        self.audit(
            "symlink",
            &format!("{} -> {}", vfs::join(&link), vfs::join(&target)),
            lm.label(),
        );
        Ok(ok(id))
    }
}

impl SftpHandler {
    /// Attributes of a path on a remote share; `None` when the path is not on one.
    async fn remote_stat(&mut self, parts: &[String]) -> Reply<Option<FileAttributes>> {
        let Some((mount, pool, rpath)) = self.remote(parts).await? else {
            return Ok(None);
        };
        if parts.len() == mount.vparts.len() {
            return Ok(Some(fs::synthetic_dir_attrs())); // the mount point answers even offline
        }
        if !mount.perm.read {
            return Err(denied());
        }
        pool.stat(&rpath).await.map(Some).map_err(fs_err)
    }

    async fn delete(&mut self, id: u32, path: SftpString, dir: bool) -> Reply<Status> {
        let parts = parts(&path)?;
        self.not_reserved(&parts).await?;
        let op = if dir { "rmdir" } else { "remove" };
        if let Some((mount, pool, rpath)) = self.remote(&parts).await? {
            if !mount.perm.delete {
                return Err(denied());
            }
            pool.remove(&rpath, dir).await.map_err(fs_err)?;
            self.audit(op, &vfs::join(&parts), mount.label());
            return Ok(ok(id));
        }
        let (mount, real) = self.real(&parts, false).await?;
        if !mount.perm.delete {
            return Err(denied());
        }
        let placed = self.fs.delete(real, dir, &mount).await.map_err(fs_err)?;
        self.audit(op, &vfs::join(&placed.vparts), placed.mount.label());
        Ok(ok(id))
    }
}

/// A directory entry whose `ls -l` line shows links as `l`, which russh-sftp's own
/// longname does not (it knows only `d` and `-`).
fn entry(name: String, attrs: FileAttributes) -> File {
    let mut file = File::new(name, attrs);
    if file
        .attrs
        .permissions
        .is_some_and(|p| p & 0o170000 == 0o120000)
        && let Some(rest) = file.longname.get(1..)
    {
        file.longname = format!("l{rest}");
    }
    file
}
