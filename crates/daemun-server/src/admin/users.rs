//! SFTP account management. The running server is the only writer of users.toml.

use daemun_core::api::{
    AdminError, AdminResult, Event, MountImport, NewUser, SshKeyInfo, UserInfo, UserPatch,
};
use daemun_core::config::Config;
use daemun_core::mountcsv::{self, ImportReport};
use daemun_core::reason::Reason;
use daemun_core::shares::ShareDb;
use daemun_core::size::ByteSize;
use daemun_core::sshkey::SshKey;
use daemun_core::users::{self, Mount, User, UserDb};

use crate::fs::quota::user_key;

use super::AdminService;

impl AdminService {
    pub fn list_users(&self) -> Vec<UserInfo> {
        self.state
            .users()
            .users()
            .iter()
            .map(|u| UserInfo {
                name: u.name.clone(),
                home: u.home.clone(),
                perm: u.perm,
                enabled: u.enabled,
                shell: u.shell,
                quota: u.quota,
                used: self.state.quota.get(&user_key(&u.name)).map(|q| q.used()),
                mounts: u.mounts.clone(),
                agents: u.agents.clone(),
                keys: SshKeyInfo::list(&u.keys),
                key_only: u.key_only,
            })
            .collect()
    }

    pub async fn add_user(&self, user: NewUser) -> AdminResult<()> {
        users::validate_name(&user.name).map_err(invalid)?;
        users::validate_password(&user.name, &user.password).map_err(invalid)?;
        let home = users::normalize_home(&user.home).map_err(invalid)?;
        let mounts = check_mounts(&self.state.shares(), &user.mounts)?;
        let name = user.name.clone();
        let detail = format!(
            "home={} perm={} shell={} keys={} agents={}",
            home.display(),
            user.perm,
            user.shell,
            user.keys.len(),
            user.agents.join(",")
        );
        self.edit_users(move |db| {
            if db.get(&user.name).is_some() {
                return Err(Reason::UserExists {
                    name: user.name.clone(),
                }
                .into());
            }
            db.add(&user.name, &user.password, home, user.perm)?;
            db.set_shell(&user.name, user.shell)?;
            db.set_quota(&user.name, quota_setting(user.quota))?;
            db.set_mounts(&user.name, &mounts)?;
            db.set_agents(&user.name, &user.agents).map_err(invalid)?;
            db.set_keys(&user.name, &user.keys).map_err(invalid)?;
            db.set_key_only(&user.name, user.key_only)
                .map_err(invalid)?;
            Ok(())
        })
        .await?;
        audit("user-add", &name, &detail);
        Ok(())
    }

    pub async fn update_user(&self, name: &str, patch: UserPatch) -> AdminResult<()> {
        if let Some(pw) = &patch.password {
            users::validate_password(name, pw).map_err(invalid)?;
        }
        let home = match &patch.home {
            Some(h) => Some(users::normalize_home(h).map_err(invalid)?),
            None => None,
        };
        // A new password is usually a reaction to a leak: whoever logged in with the old one
        // goes too, as do `ssh -J` hops made under agent rights that changed.
        let disable =
            patch.enabled == Some(false) || patch.password.is_some() || patch.agents.is_some();
        let detail = changes(&patch);
        // Taking shell rights or a key away, or the password as a way in, also ends the
        // sessions already open. Only a change counts: forms send `shell: false` on every save.
        let revoked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let revoked_in = revoked.clone();
        let target = name.to_string();
        self.edit_users(move |db| {
            if db.get(&target).is_none() {
                return Err(Reason::UserNotFound {
                    name: target.to_string(),
                }
                .into());
            }
            if let Some(pw) = &patch.password {
                db.set_password(&target, pw)?;
            }
            if let Some(home) = home {
                db.set_home(&target, home)?;
            }
            if let Some(perm) = patch.perm {
                db.set_perm(&target, perm)?;
            }
            if let Some(enabled) = patch.enabled {
                db.set_enabled(&target, enabled)?;
            }
            if let Some(shell) = patch.shell {
                let had = db.get(&target).is_some_and(|u| u.shell);
                revoked_in.store(had && !shell, std::sync::atomic::Ordering::Relaxed);
                db.set_shell(&target, shell)?;
            }
            if patch.quota.is_some() {
                db.set_quota(&target, quota_setting(patch.quota))?;
            }
            if let Some(agents) = &patch.agents {
                db.set_agents(&target, agents).map_err(invalid)?;
            }
            let before = db
                .get(&target)
                .map(|u| (u.keys.clone(), u.key_only))
                .unwrap_or_default();
            // Turned off before keys go and on after they come, so both fit in one change.
            if patch.key_only == Some(false) {
                db.set_key_only(&target, false).map_err(invalid)?;
            }
            if let Some(keys) = &patch.keys {
                db.set_keys(&target, keys).map_err(invalid)?;
            }
            if patch.key_only == Some(true) {
                db.set_key_only(&target, true).map_err(invalid)?;
            }
            if db.get(&target).is_some_and(|u| login_narrowed(&before, u)) {
                revoked_in.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(())
        })
        .await?;
        audit("user-update", name, &detail);
        if disable || revoked.load(std::sync::atomic::Ordering::Relaxed) {
            self.kick_user(name);
        }
        Ok(())
    }

    /// Checks a CSV of account mounts and, unless it is a dry run or has errors, applies it
    /// all at once. Connected sessions see the change on their next request.
    pub async fn import_mounts(&self, req: MountImport) -> AdminResult<ImportReport> {
        let shares = self.state.shares();
        let share = {
            let shares = shares.clone();
            move |n: &str| shares.get(n).map(|s| s.name.clone())
        };
        let first = mountcsv::plan(
            &req.csv,
            &req.encoding,
            req.mode,
            &self.state.users(),
            &share,
        );
        if req.dry_run || !first.report.errors.is_empty() || first.mounts.is_empty() {
            return Ok(first.report);
        }
        // Planned again under the lock, against the accounts as they are now.
        let out = std::sync::Arc::new(std::sync::Mutex::new(None));
        let out_in = out.clone();
        self.edit_users(move |db| {
            let plan = mountcsv::plan(&req.csv, &req.encoding, req.mode, db, &share);
            if !plan.report.errors.is_empty() {
                return Err(Reason::ImportStale.into());
            }
            for (user, mounts) in &plan.mounts {
                db.set_mounts(user, mounts)?;
            }
            *out_in.lock().expect("import lock poisoned") = Some(plan.report);
            Ok(())
        })
        .await?;
        let mut report = out
            .lock()
            .expect("import lock poisoned")
            .take()
            .unwrap_or_default();
        report.applied = true;
        let mode = match req.mode {
            mountcsv::ImportMode::Merge => "merge",
            mountcsv::ImportMode::Replace => "replace",
        };
        let users: Vec<&str> = report.changes.iter().map(|c| c.user.as_str()).collect();
        tracing::info!(target: "audit", user = "", peer = "admin", op = "mount-import", path = %format!("{} rows={} users={}", mode, report.rows, users.join(" ")));
        Ok(report)
    }

    pub fn export_mounts(&self, user: Option<&str>) -> AdminResult<String> {
        let db = self.state.users();
        if let Some(u) = user
            && db.get(u).is_none()
        {
            return Err(Reason::UserNotFound {
                name: u.to_string(),
            }
            .into());
        }
        Ok(mountcsv::export(&db, user))
    }

    /// Replaces a user's mounts. Connected sessions see the change on their next request.
    pub async fn set_user_mounts(&self, name: &str, mounts: Vec<Mount>) -> AdminResult<()> {
        let mounts = check_mounts(&self.state.shares(), &mounts)?;
        let target = name.to_string();
        let detail = mounts
            .iter()
            .map(|m| format!("{}={}", m.path, m.share))
            .collect::<Vec<_>>()
            .join(",");
        self.edit_users(move |db| {
            if db.get(&target).is_none() {
                return Err(Reason::UserNotFound {
                    name: target.to_string(),
                }
                .into());
            }
            db.set_mounts(&target, &mounts)?;
            Ok(())
        })
        .await?;
        tracing::info!(target: "audit", user = %name, peer = "admin", op = "user-mount", path = %detail);
        Ok(())
    }

    /// Removes the account and disconnects its sessions.
    pub async fn remove_user(&self, name: &str) -> AdminResult<()> {
        let target = name.to_string();
        self.edit_users(move |db| {
            if db.get(&target).is_none() {
                return Err(Reason::UserNotFound {
                    name: target.to_string(),
                }
                .into());
            }
            db.remove(&target)?;
            Ok(())
        })
        .await?;
        audit("user-del", name, "");
        self.kick_user(name);
        Ok(())
    }

    /// Re-reads users.toml and config.toml. The SSH port and protocol settings stay as they
    /// are until a port change or restart.
    pub async fn reload(&self) -> AdminResult<()> {
        let _guard = self.users_lock.lock().await;
        let dir = self.dir.clone();
        let (db, shares, mut cfg) = tokio::task::spawn_blocking(move || {
            Ok::<_, anyhow::Error>((
                UserDb::load(&dir.users_file())?,
                ShareDb::load(&dir.shares_file())?,
                Config::load_or_init(&dir)?,
            ))
        })
        .await
        .map_err(|e| AdminError::Internal(e.to_string().into()))??;
        {
            let mut live = self.config.write().expect("config lock poisoned");
            cfg.server = live.server.clone();
            *live = cfg;
        }
        // Accounts edited by hand lose their sessions the same way as through the API.
        let old = self.state.users();
        let gone: Vec<String> = old
            .users()
            .iter()
            .filter(|u| match db.get(&u.name) {
                None => true,
                Some(n) => {
                    !n.enabled
                        || (u.shell && !n.shell)
                        || n.hash != u.hash
                        || n.agents != u.agents
                        || login_narrowed(&(u.keys.clone(), u.key_only), n)
                }
            })
            .map(|u| u.name.clone())
            .collect();
        self.state.replace_shares(shares);
        self.state.replace_users(db);
        for name in &gone {
            self.kick_user(name);
        }
        self.state.emit(Event::SharesChanged);
        self.state.emit(Event::UsersChanged);
        Ok(())
    }

    /// Applies `change` to a copy of the accounts, saves it, then swaps it in.
    pub(super) async fn edit_users<F>(&self, change: F) -> AdminResult<()>
    where
        F: FnOnce(&mut UserDb) -> AdminResult<()> + Send + 'static,
    {
        let _guard = self.users_lock.lock().await;
        let mut db = (*self.state.users()).clone();
        let path = self.dir.users_file();
        // Hashing and the file write both block.
        let db = tokio::task::spawn_blocking(move || {
            change(&mut db)?;
            db.save(&path)?;
            Ok::<_, AdminError>(db)
        })
        .await
        .map_err(|e| AdminError::Internal(e.to_string().into()))??;
        self.state.replace_users(db);
        self.state.emit(Event::UsersChanged);
        Ok(())
    }

    fn kick_user(&self, name: &str) {
        for s in self.state.sessions.list() {
            if s.user.eq_ignore_ascii_case(name) {
                let _ = self.state.sessions.kick(s.id);
            }
        }
    }
}

/// Normal form of `mounts`, each naming a share that exists.
pub(super) fn check_mounts(shares: &ShareDb, mounts: &[Mount]) -> AdminResult<Vec<Mount>> {
    let mounts = users::normalize_mounts(mounts).map_err(invalid)?;
    for m in &mounts {
        if shares.get(&m.share).is_none() {
            return Err(Reason::MountShareMissing {
                share: m.share.clone(),
            }
            .into());
        }
    }
    Ok(mounts)
}

/// `0` (or nothing) means no limit.
pub(super) fn quota_setting(q: Option<ByteSize>) -> Option<ByteSize> {
    q.filter(|q| q.0 > 0)
}

pub(super) fn invalid(e: anyhow::Error) -> AdminError {
    AdminError::invalid(e)
}

/// Whether a way to log in is gone: a key, or the password.
fn login_narrowed((keys, key_only): &(Vec<String>, bool), now: &User) -> bool {
    let kept = |line: &String| {
        now.keys.contains(line) || SshKey::parse(line).is_ok_and(|k| now.has_key(&k.blob))
    };
    (now.key_only && !key_only) || !keys.iter().all(kept)
}

/// What a patch changes, for the audit log. The password only by name.
fn changes(p: &UserPatch) -> String {
    let mut out = Vec::new();
    if p.password.is_some() {
        out.push("password".to_string());
    }
    if let Some(home) = &p.home {
        out.push(format!("home={}", home.display()));
    }
    if let Some(perm) = p.perm {
        out.push(format!("perm={perm}"));
    }
    for (name, value) in [
        ("enabled", p.enabled),
        ("shell", p.shell),
        ("key_only", p.key_only),
    ] {
        if let Some(value) = value {
            out.push(format!("{name}={value}"));
        }
    }
    if let Some(quota) = p.quota {
        out.push(format!("quota={quota}"));
    }
    if let Some(agents) = &p.agents {
        out.push(format!("agents={}", agents.join(",")));
    }
    if let Some(keys) = &p.keys {
        let list: Vec<String> = SshKeyInfo::list(keys)
            .into_iter()
            .map(|k| k.fingerprint)
            .collect();
        out.push(format!("keys={}", list.join(",")));
    }
    out.join(" ")
}

fn audit(op: &str, user: &str, detail: &str) {
    tracing::info!(target: "audit", user = %user, peer = "admin", op, path = "", detail);
}
