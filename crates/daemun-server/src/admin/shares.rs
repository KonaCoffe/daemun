//! Shared folders (docs/DESIGN.md §16.11). The running server is the only writer of
//! shares.toml; changes reach connected sessions on their next request.

use std::path::Path;

use daemun_core::api::{
    AdminError, AdminResult, Event, HealthState, NewShare, ShareInfo, SharePatch, ShareTestReport,
    ShareTestStep,
};
use daemun_core::reason::Reason;
use daemun_core::shares::{self, Share, ShareDb, ShareKind};
use daemun_core::users;

use super::AdminService;
use super::users::{invalid, quota_setting};
use crate::fs::quota::share_key;

impl AdminService {
    pub fn list_shares(&self) -> Vec<ShareInfo> {
        let users = self.state.users();
        self.state
            .shares()
            .shares()
            .iter()
            .map(|s| {
                let (kind, has_password, has_key) = s.kind.redacted();
                ShareInfo {
                    name: s.name.clone(),
                    kind,
                    quota: s.quota,
                    used: self.state.quota.get(&share_key(&s.name)).map(|q| q.used()),
                    allow_symlink_create: s.allow_symlink_create,
                    mounted_by: mounted_by(&users, &s.name),
                    has_password,
                    has_key,
                    health: s
                        .kind
                        .is_remote()
                        .then(|| self.state.remotes.health(&s.name)),
                }
            })
            .collect()
    }

    pub async fn add_share(&self, share: NewShare) -> AdminResult<()> {
        shares::validate_share_name(&share.name).map_err(invalid)?;
        let mut kind = check_kind(&share.kind)?;
        let secrets = share.secrets.clone();
        kind.set_secrets(secrets.password, secrets.key, secrets.key_passphrase)
            .map_err(invalid)?;
        let name = share.name.clone();
        self.edit_shares(move |db, _| {
            if db.get(&share.name).is_some() {
                return Err(Reason::ShareExists {
                    name: share.name.clone(),
                }
                .into());
            }
            db.add(Share {
                name: share.name,
                kind,
                quota: quota_setting(share.quota),
                allow_symlink_create: share.allow_symlink_create,
            })
            .map_err(invalid)?;
            Ok(())
        })
        .await?;
        audit("share-add", &name);
        Ok(())
    }

    /// Changes a share. A new location makes open files in it fail (their mount changed);
    /// sessions stay connected.
    pub async fn update_share(&self, name: &str, patch: SharePatch) -> AdminResult<()> {
        let kind = match &patch.kind {
            Some(k) => Some(check_kind(k)?),
            None => None,
        };
        let target = name.to_string();
        self.edit_shares(move |db, _| {
            let s = db.get_mut(&target).map_err(|_| {
                AdminError::from(Reason::ShareNotFound {
                    name: target.to_string(),
                })
            })?;
            if let Some(mut kind) = kind {
                if std::mem::discriminant(&kind) != std::mem::discriminant(&s.kind) {
                    return Err(Reason::ShareKindFixed.into());
                }
                kind.keep_secrets_from(&s.kind);
                s.kind = kind;
            }
            if let Some(opts) = &patch.opts {
                s.kind = s.kind.with_opts(opts).map_err(invalid)?;
            }
            let secrets = patch.secrets;
            s.kind
                .set_secrets(secrets.password, secrets.key, secrets.key_passphrase)
                .map_err(invalid)?;
            if patch.quota.is_some() {
                s.quota = quota_setting(patch.quota);
            }
            if let Some(allow) = patch.allow_symlink_create {
                s.allow_symlink_create = allow;
            }
            s.check().map_err(invalid)?;
            Ok(())
        })
        .await?;
        audit("share-update", name);
        Ok(())
    }

    /// Deletes a share. Refused while accounts mount it, unless `force`, which removes those
    /// mounts too.
    pub async fn remove_share(&self, name: &str, force: bool) -> AdminResult<()> {
        let target = name.to_string();
        // Checked under the lock, so a mount added meanwhile is not dropped unasked.
        self.edit_shares(move |db, accounts| {
            if db.get(&target).is_none() {
                return Err(AdminError::from(Reason::ShareNotFound {
                    name: target.to_string(),
                }));
            }
            let users = mounted_by(accounts, &target);
            if !users.is_empty() && !force {
                return Err(Reason::ShareMounted {
                    name: target.to_string(),
                    users: users.join(", "),
                }
                .into());
            }
            db.remove(&target)?;
            accounts.unmount_share(&target);
            Ok(())
        })
        .await?;
        audit("share-del", name);
        Ok(())
    }

    /// Checks that the share's folder exists and can be listed and written; for a remote
    /// share, also the connection, the login and (SFTP) the host key.
    pub async fn test_share(&self, name: &str) -> AdminResult<ShareTestReport> {
        let find = || {
            self.state.shares().get(name).cloned().ok_or_else(|| {
                AdminError::from(Reason::ShareNotFound {
                    name: name.to_string(),
                })
            })
        };
        let share = find()?;
        if let ShareKind::Local { path } = &share.kind {
            let path = path.clone();
            return tokio::task::spawn_blocking(move || test_local(&path))
                .await
                .map_err(|e| AdminError::Internal(e.to_string().into()));
        }
        let mut outcome = crate::remote::test(&self.state.remotes, &share.kind).await;
        if let Some(refused) = &outcome.certificate
            && self.renew_pin(name, refused).await
        {
            outcome = crate::remote::test(&self.state.remotes, &find()?.kind).await;
        }
        let steps: Vec<_> = outcome
            .steps
            .into_iter()
            .map(|(step, r)| ShareTestStep {
                step: step.into(),
                ok: r.is_ok(),
                message: r.err(),
            })
            .collect();
        Ok(ShareTestReport {
            ok: steps.iter().all(|s| s.ok),
            steps,
            host_key: outcome.host_key,
            certificate: outcome.certificate,
        })
    }

    /// Trusts what `share test` showed: an SFTP share's host key (`SHA256:...`) or an FTPS
    /// share's certificate (`AB:CD:...`).
    pub async fn trust_share(&self, name: &str, fingerprint: &str) -> AdminResult<()> {
        if self.state.remotes.own_host_key() == Some(fingerprint.trim()) {
            return Err(Reason::ShareSelfRelay.into());
        }
        let (target, fp) = (name.to_string(), fingerprint.to_string());
        self.edit_shares(move |db, _| {
            let s = db.get_mut(&target).map_err(|_| {
                AdminError::from(Reason::ShareNotFound {
                    name: target.to_string(),
                })
            })?;
            s.kind.trust(&fp).map_err(invalid)
        })
        .await?;
        tracing::info!(target: "audit", user = "", peer = "admin", op = "share-trust", path = %name, host_key = %fingerprint.trim());
        Ok(())
    }

    /// "Reconnect now" for a remote share (§20.3): drops its connections, forgets the wait
    /// and tries at once. Returns the state it ends in.
    pub async fn reconnect_share(&self, name: &str) -> AdminResult<daemun_core::api::ShareHealth> {
        let shares = self.state.shares();
        let s = shares.get(name).ok_or_else(|| {
            AdminError::from(Reason::ShareNotFound {
                name: name.to_string(),
            })
        })?;
        if !s.kind.is_remote() {
            return Err(Reason::ShareNotRemote {
                name: s.name.clone(),
            }
            .into());
        }
        let remotes = &self.state.remotes;
        let mut health = remotes
            .reconnect(&s.name, &s.kind, &s.kind.fingerprint())
            .await;
        if health.state != HealthState::Connected
            && let Some(refused) = remotes.refused(&s.name)
            && self.renew_pin(&s.name, &refused).await
            && let Some(s) = self.state.shares().get(name)
        {
            health = remotes
                .reconnect(&s.name, &s.kind, &s.kind.fingerprint())
                .await;
        }
        tracing::info!(target: "audit", user = "", peer = "admin", op = "share-reconnect", path = %s.name, state = ?health.state);
        Ok(health)
    }

    /// Recounts quota usage of every limited folder now.
    pub fn quota_rescan(&self) {
        self.state.rescan(self.state.quota.all());
    }

    /// Applies `change` to copies of the shares and the accounts (mounts refer to shares),
    /// saves whichever changed, and swaps them in.
    pub(super) async fn edit_shares<F>(&self, change: F) -> AdminResult<()>
    where
        F: FnOnce(&mut ShareDb, &mut users::UserDb) -> AdminResult<()> + Send + 'static,
    {
        let _guard = self.users_lock.lock().await;
        let mut shares = (*self.state.shares()).clone();
        let mut accounts = (*self.state.users()).clone();
        let before = toml::to_string(&accounts).unwrap_or_default();
        let (shares_file, users_file) = (self.dir.shares_file(), self.dir.users_file());
        let (shares, accounts, users_changed) = tokio::task::spawn_blocking(move || {
            change(&mut shares, &mut accounts)?;
            shares.save(&shares_file)?;
            let changed = toml::to_string(&accounts).unwrap_or_default() != before;
            if changed {
                accounts.save(&users_file)?;
            }
            Ok::<_, AdminError>((shares, accounts, changed))
        })
        .await
        .map_err(|e| AdminError::Internal(e.to_string().into()))??;
        self.state.replace_shares(shares);
        if users_changed {
            self.state.replace_users(accounts);
            self.state.emit(Event::UsersChanged);
        }
        self.state.emit(Event::SharesChanged);
        Ok(())
    }
}

fn mounted_by(users: &users::UserDb, share: &str) -> Vec<String> {
    users
        .users()
        .iter()
        .filter(|u| u.mounts.iter().any(|m| m.share.eq_ignore_ascii_case(share)))
        .map(|u| u.name.clone())
        .collect()
}

/// Validates a location and returns it in normal form.
fn check_kind(kind: &ShareKind) -> AdminResult<ShareKind> {
    match kind {
        // Remote options were checked when they were read.
        ShareKind::Ftp(_) | ShareKind::Sftp(_) | ShareKind::Agent(_) => Ok(kind.clone()),
        ShareKind::Local { path } => Ok(ShareKind::Local {
            path: users::normalize_home(path).map_err(|e| {
                let network = path.to_string_lossy().starts_with(r"\\");
                match e.downcast_ref::<Reason>() {
                    Some(Reason::FolderMissing { path }) if network => {
                        AdminError::from(Reason::NetworkFolderMissing { path: path.clone() })
                    }
                    _ => AdminError::invalid(e),
                }
            })?,
        }),
    }
}

fn test_local(path: &Path) -> ShareTestReport {
    let mut steps = Vec::new();
    let mut step = |name: &str, r: Result<(), String>| {
        let ok = r.is_ok();
        steps.push(ShareTestStep {
            step: name.into(),
            ok,
            message: r.err(),
        });
        ok
    };
    let unc = path.to_string_lossy().starts_with(r"\\");
    let explain = |e: std::io::Error| {
        if unc && e.kind() == std::io::ErrorKind::PermissionDenied {
            format!(
                "{e}: the service reaches network shares as this computer's account (DOMAIN\\HOST$); grant it access on the share"
            )
        } else {
            e.to_string()
        }
    };
    let ok = step(
        "folder",
        match std::fs::metadata(path) {
            Ok(m) if m.is_dir() => Ok(()),
            Ok(_) => Err("not a folder".into()),
            Err(e) => Err(explain(e)),
        },
    ) && step("list", std::fs::read_dir(path).map(|_| ()).map_err(explain))
        && step("write", {
            let probe = path.join(format!(".daemun-test-{}", std::process::id()));
            std::fs::write(&probe, b"daemun")
                .and_then(|()| std::fs::remove_file(&probe))
                .map_err(explain)
        });
    ShareTestReport {
        ok,
        steps,
        host_key: None,
        certificate: None,
    }
}

fn audit(op: &str, share: &str) {
    tracing::info!(target: "audit", user = "", peer = "admin", op, path = %share);
}
