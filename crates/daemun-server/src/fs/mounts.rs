//! One user's view of the file system: the home at `/` plus the shared folders mounted into
//! it (docs/DESIGN.md §16.3).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use daemun_core::perm::Perm;
use daemun_core::shares::{ShareDb, ShareKind};
use daemun_core::users::User;
use daemun_core::vfs;

use super::quota::{QuotaRegistry, Usage, share_key, user_key};
use super::win;

pub struct MountPoint {
    /// Where the user sees it; empty for the home.
    pub vparts: Vec<String>,
    /// The share's name; `None` for the home.
    pub share: Option<String>,
    /// The canonical folder on disk, or why it is not available.
    pub root: Result<PathBuf, String>,
    root_key: String,
    /// The user's permissions intersected with the mount's.
    pub perm: Perm,
    pub usage: Option<Arc<Usage>>,
    pub allow_symlink_create: bool,
    /// Identifies this mount across rebuilds: an open handle stays valid only while a mount
    /// with the same key exists.
    pub key: String,
    /// Set for a share on another server; `root` is then an error, so nothing local reaches it.
    pub remote: Option<RemoteMount>,
}

/// A mount of an FTP or SFTP share.
pub struct RemoteMount {
    pub kind: ShareKind,
    /// Changes whenever the share's settings do, so open files and pools follow.
    pub fingerprint: String,
    /// The remote folder shown at the mount point.
    pub base: String,
}

impl MountPoint {
    pub fn vpath(&self) -> String {
        vfs::join(&self.vparts)
    }

    pub fn root(&self) -> Result<&Path, String> {
        self.root.as_deref().map_err(Clone::clone)
    }

    /// The share name for audit records: `home` or the share.
    pub fn label(&self) -> &str {
        self.share.as_deref().unwrap_or("home")
    }
}

pub struct MountTable {
    /// Longest virtual path first, so the first prefix match is the right one.
    mounts: Vec<Arc<MountPoint>>,
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn starts_with_ci(parts: &[String], prefix: &[String]) -> bool {
    parts.len() >= prefix.len() && parts.iter().zip(prefix).all(|(a, b)| eq_ci(a, b))
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    match std::fs::canonicalize(path) {
        Ok(p) if p.is_dir() => Ok(p),
        Ok(_) => Err(format!("{} is not a folder", path.display())),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

impl MountTable {
    /// Builds the table (blocking: it resolves every mount's folder on disk).
    pub fn build(user: &User, shares: &ShareDb, quota: &QuotaRegistry) -> Self {
        let mut mounts = Vec::with_capacity(user.mounts.len() + 1);
        mounts.push(Self::point(
            Vec::new(),
            None,
            canonical(&user.home),
            user.home_perm.unwrap_or(user.perm),
            quota.get(&user_key(&user.name)),
            false,
            None,
        ));
        for m in &user.mounts {
            let Ok(vparts) = vfs::split(m.path.as_bytes()) else {
                continue;
            };
            let share = shares.get(&m.share);
            let sub = m
                .sub
                .as_deref()
                .and_then(|s| vfs::split(s.as_bytes()).ok())
                .unwrap_or_default();
            let mut remote = None;
            let root = match share.map(|s| &s.kind) {
                None => Err(format!("share '{}' does not exist", m.share)),
                Some(ShareKind::Local { path }) => {
                    canonical(&sub.iter().fold(path.clone(), |p, c| p.join(c)))
                }
                Some(kind @ (ShareKind::Ftp(_) | ShareKind::Sftp(_) | ShareKind::Agent(_))) => {
                    let root = match kind {
                        ShareKind::Ftp(f) => f.root.clone(),
                        ShareKind::Sftp(f) => f.root.clone(),
                        ShareKind::Agent(a) => a.base(),
                        ShareKind::Local { .. } => unreachable!(),
                    };
                    remote = Some(RemoteMount {
                        kind: kind.clone(),
                        fingerprint: kind.fingerprint(),
                        base: crate::remote::join(&root, &sub),
                    });
                    Err(format!("share '{}' is on another server", m.share))
                }
            };
            mounts.push(Self::point(
                vparts,
                Some(m.share.clone()),
                root,
                user.perm.intersect(m.perm),
                share.and_then(|s| quota.get(&share_key(&s.name))),
                share.is_some_and(|s| s.allow_symlink_create),
                remote,
            ));
        }
        mounts.sort_by_key(|m| std::cmp::Reverse(m.vparts.len()));
        Self { mounts }
    }

    fn point(
        vparts: Vec<String>,
        share: Option<String>,
        root: Result<PathBuf, String>,
        perm: Perm,
        usage: Option<Arc<Usage>>,
        allow_symlink_create: bool,
        remote: Option<RemoteMount>,
    ) -> Arc<MountPoint> {
        let root_key = match &remote {
            Some(r) => format!("remote:{}:{}", r.fingerprint, r.base),
            None => root.as_deref().map(win::compare_key).unwrap_or_default(),
        };
        let key = format!(
            "{}|{}|{root_key}",
            vfs::join(&vparts).to_lowercase(),
            share.as_deref().unwrap_or("").to_lowercase()
        );
        Arc::new(MountPoint {
            vparts,
            share,
            root,
            root_key,
            perm,
            usage,
            allow_symlink_create,
            key,
            remote,
        })
    }

    /// The mount holding `parts` and the components below its root.
    pub fn locate(&self, parts: &[String]) -> Option<(Arc<MountPoint>, Vec<String>)> {
        self.mounts
            .iter()
            .find(|m| starts_with_ci(parts, &m.vparts))
            .map(|m| (m.clone(), parts[m.vparts.len()..].to_vec()))
    }

    /// True for a mount point (other than `/`) or a folder above one: clients may not remove,
    /// rename or replace these.
    pub fn is_reserved(&self, parts: &[String]) -> bool {
        !parts.is_empty()
            && self
                .mounts
                .iter()
                .any(|m| !m.vparts.is_empty() && starts_with_ci(&m.vparts, parts))
    }

    /// True for a folder above a mount point that only exists because of that mount.
    pub fn is_above_mount(&self, parts: &[String]) -> bool {
        self.mounts
            .iter()
            .any(|m| m.vparts.len() > parts.len() && starts_with_ci(&m.vparts, parts))
    }

    /// Names that mounts add to the listing of `parts`: mount points directly below it and
    /// the first folder of deeper ones.
    pub fn children(&self, parts: &[String]) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for m in &self.mounts {
            if m.vparts.len() > parts.len() && starts_with_ci(&m.vparts, parts) {
                let name = &m.vparts[parts.len()];
                if !names.iter().any(|n| eq_ci(n, name)) {
                    names.push(name.clone());
                }
            }
        }
        names.sort();
        names
    }

    /// Which of this user's mounts a real (final) path is in, and where inside it. The
    /// deepest root wins, so a shared folder that sits inside the home counts as the share
    /// (its permissions and quota), however it was reached. `prefer`, the mount the path was
    /// reached through, only breaks ties between mounts of the same folder, so a share
    /// mounted twice keeps each mount's own permissions.
    pub fn map_real(
        &self,
        real: &Path,
        prefer: Option<&MountPoint>,
    ) -> Option<(Arc<MountPoint>, Vec<String>)> {
        let key = win::compare_key(real);
        let mut best: Option<(&Arc<MountPoint>, Vec<String>)> = None;
        for m in self.mounts.iter().filter(|m| m.root.is_ok()) {
            let Some(rel) = win::below(&m.root_key, &key, real) else {
                continue;
            };
            let better = match &best {
                None => true,
                Some((b, _)) if m.root_key.len() != b.root_key.len() => {
                    m.root_key.len() > b.root_key.len()
                }
                // The same folder mounted more than once: the mount it was reached
                // through, else (through a link) the one that allows the least.
                Some((b, _)) => {
                    let preferred = |x: &MountPoint| prefer.is_some_and(|p| p.key == x.key);
                    preferred(m) || (!preferred(b) && allows(m.perm) < allows(b.perm))
                }
            };
            if better {
                best = Some((m, rel));
            }
        }
        best.map(|(m, rel)| (m.clone(), rel))
    }

    pub fn by_key(&self, key: &str) -> Option<Arc<MountPoint>> {
        self.mounts.iter().find(|m| m.key == key).cloned()
    }
}

fn allows(p: Perm) -> u8 {
    [p.read, p.write, p.delete, p.mkdir]
        .into_iter()
        .map(u8::from)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemun_core::shares::Share;
    use daemun_core::users::{Mount, UserDb};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn longest_prefix_and_reserved_paths() {
        let home = tempfile::tempdir().unwrap();
        let pub_dir = tempfile::tempdir().unwrap();
        let mut shares = ShareDb::default();
        shares
            .add(Share {
                name: "pub".into(),
                kind: ShareKind::Local {
                    path: pub_dir.path().into(),
                },
                quota: None,
                allow_symlink_create: false,
            })
            .unwrap();
        let mut db = UserDb::default();
        db.add("alice", "pw", home.path().into(), Perm::ALL)
            .unwrap();
        db.set_mounts(
            "alice",
            &[
                Mount {
                    path: "/공용".into(),
                    share: "pub".into(),
                    sub: None,
                    perm: "r".parse().unwrap(),
                },
                Mount {
                    path: "/a/b".into(),
                    share: "missing".into(),
                    sub: None,
                    perm: Perm::ALL,
                },
            ],
        )
        .unwrap();
        let quota = QuotaRegistry::new(home.path().join("usage.toml"));
        let t = MountTable::build(db.get("alice").unwrap(), &shares, &quota);

        let (m, rel) = t.locate(&s(&["공용", "x.txt"])).unwrap();
        assert_eq!(m.share.as_deref(), Some("pub"));
        assert_eq!(rel, s(&["x.txt"]));
        assert!(m.perm.read && !m.perm.write);
        // Component boundaries: `/공용x` is in the home.
        assert!(t.locate(&s(&["공용x"])).unwrap().0.share.is_none());
        assert!(t.locate(&s(&["a", "b"])).unwrap().0.root.is_err());

        assert!(t.is_reserved(&s(&["공용"])));
        assert!(t.is_reserved(&s(&["A"])));
        assert!(!t.is_reserved(&s(&["공용", "x"])));
        assert!(!t.is_reserved(&[]));
        assert!(t.is_above_mount(&s(&["a"])));
        assert_eq!(t.children(&[]), s(&["a", "공용"]));
        assert_eq!(t.children(&s(&["a"])), s(&["b"]));

        let real = std::fs::canonicalize(pub_dir.path())
            .unwrap()
            .join("sub")
            .join("f");
        let (m, rel) = t.map_real(&real, None).unwrap();
        assert_eq!(m.share.as_deref(), Some("pub"));
        assert_eq!(rel, s(&["sub", "f"]));
        assert!(t.map_real(Path::new(r"C:\Windows\x"), None).is_none());
    }
}
