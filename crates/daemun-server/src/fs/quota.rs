//! Space limits for local folders (docs/DESIGN.md §16.10).
//!
//! A limit belongs to a user's home (`user:<name>`) or to a share (`share:<name>`). Only
//! folders with a limit are tracked. Usage comes from a scan at startup, then changes with
//! every write and delete made through Daemun, and a periodic rescan corrects for changes
//! made outside it. Until the first scan of a folder finishes, the last saved figure is used.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use daemun_core::shares::{ShareDb, ShareKind};
use daemun_core::users::UserDb;
use serde::{Deserialize, Serialize};

pub struct Usage {
    pub key: String,
    root: Mutex<PathBuf>,
    limit: AtomicU64,
    used: AtomicU64,
}

impl Usage {
    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    pub fn root(&self) -> PathBuf {
        self.root.lock().expect("quota lock poisoned").clone()
    }

    /// Reserves `n` more bytes; false if that would pass the limit.
    pub fn try_add(&self, n: u64) -> bool {
        if n == 0 {
            return true;
        }
        let limit = self.limit();
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let next = used.saturating_add(n);
            if limit != 0 && next > limit {
                return false;
            }
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return true,
                Err(now) => used = now,
            }
        }
    }

    pub fn sub(&self, n: u64) {
        let mut used = self.used.load(Ordering::Relaxed);
        while let Err(now) = self.used.compare_exchange_weak(
            used,
            used.saturating_sub(n),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            used = now;
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct UsageFile {
    #[serde(default)]
    used: BTreeMap<String, u64>,
}

pub struct QuotaRegistry {
    entries: Mutex<HashMap<String, Arc<Usage>>>,
    file: PathBuf,
    saved: BTreeMap<String, u64>,
}

pub fn user_key(name: &str) -> String {
    format!("user:{}", name.to_lowercase())
}

pub fn share_key(name: &str) -> String {
    format!("share:{}", name.to_lowercase())
}

impl QuotaRegistry {
    pub fn new(file: PathBuf) -> Self {
        let saved = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| toml::from_str::<UsageFile>(&t).ok())
            .unwrap_or_default()
            .used;
        Self {
            entries: Mutex::new(HashMap::new()),
            file,
            saved,
        }
    }

    pub fn get(&self, key: &str) -> Option<Arc<Usage>> {
        self.entries
            .lock()
            .expect("quota lock poisoned")
            .get(key)
            .cloned()
    }

    pub fn all(&self) -> Vec<Arc<Usage>> {
        self.entries
            .lock()
            .expect("quota lock poisoned")
            .values()
            .cloned()
            .collect()
    }

    /// Brings the tracked folders in line with the accounts and shares. Returns the ones
    /// that are new or moved, which need a scan.
    pub fn sync(&self, users: &UserDb, shares: &ShareDb) -> Vec<Arc<Usage>> {
        let mut wanted: Vec<(String, PathBuf, u64)> = Vec::new();
        for u in users.users() {
            if let Some(q) = u.quota {
                wanted.push((user_key(&u.name), u.home.clone(), q.0));
            }
        }
        for s in shares.shares() {
            if let (Some(q), ShareKind::Local { path }) = (s.quota, &s.kind) {
                wanted.push((share_key(&s.name), path.clone(), q.0));
            }
        }
        let mut entries = self.entries.lock().expect("quota lock poisoned");
        entries.retain(|k, _| wanted.iter().any(|(w, _, _)| w == k));
        let mut rescan = Vec::new();
        for (key, root, limit) in wanted {
            match entries.get(&key) {
                Some(u) => {
                    u.limit.store(limit, Ordering::Relaxed);
                    let mut r = u.root.lock().expect("quota lock poisoned");
                    if *r != root {
                        *r = root;
                        rescan.push(u.clone());
                    }
                }
                None => {
                    let u = Arc::new(Usage {
                        used: AtomicU64::new(self.saved.get(&key).copied().unwrap_or(0)),
                        key: key.clone(),
                        root: Mutex::new(root),
                        limit: AtomicU64::new(limit),
                    });
                    entries.insert(key, u.clone());
                    rescan.push(u);
                }
            }
        }
        rescan
    }

    /// Recounts `usage` from disk (blocking) and saves every figure.
    pub fn scan(&self, usage: &Usage) {
        let root = usage.root();
        let total = folder_size(&root);
        usage.used.store(total, Ordering::Relaxed);
        tracing::info!(key = %usage.key, bytes = total, root = %root.display(), "quota usage scanned");
        self.save();
    }

    fn save(&self) {
        let used = self
            .all()
            .iter()
            .map(|u| (u.key.clone(), u.used()))
            .collect();
        if let Ok(text) = toml::to_string(&UsageFile { used }) {
            let _ = daemun_core::fsutil::write_atomic(&self.file, text.as_bytes());
        }
    }
}

/// Total size of the regular files under `root`. Links and junctions are not followed,
/// so a file is counted once, where it really is.
pub fn folder_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_and_counts() {
        let u = Usage {
            key: "user:a".into(),
            root: Mutex::new(PathBuf::new()),
            limit: AtomicU64::new(100),
            used: AtomicU64::new(90),
        };
        assert!(u.try_add(10));
        assert!(!u.try_add(1));
        u.sub(50);
        assert_eq!(u.used(), 50);
        u.sub(500);
        assert_eq!(u.used(), 0);
        u.limit.store(0, Ordering::Relaxed);
        assert!(u.try_add(u64::MAX));
    }

    #[test]
    fn sizes_a_tree() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a").join("x"), vec![0u8; 1000]).unwrap();
        std::fs::write(dir.path().join("y"), vec![0u8; 24]).unwrap();
        assert_eq!(folder_size(dir.path()), 1024);
    }
}
