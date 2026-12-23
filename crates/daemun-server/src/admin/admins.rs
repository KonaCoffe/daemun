//! Web console administrators (docs/DESIGN.md §12.4). The console rereads admins.toml when it
//! changes, so what is saved here applies to the next request.

use daemun_core::admins::AdminDb;
use daemun_core::api::{AdminError, AdminInfo, AdminPatch, AdminResult, NewAdmin};
use daemun_core::reason::Reason;
use daemun_core::setup;

use super::AdminService;

impl AdminService {
    pub fn list_admins(&self) -> AdminResult<Vec<AdminInfo>> {
        Ok(AdminDb::load(&self.dir.admins_file())?
            .admins()
            .iter()
            .map(|a| AdminInfo {
                name: a.name.clone(),
                server: a.is_server_admin(),
                terminal: a.terminal,
            })
            .collect())
    }

    pub async fn add_admin(&self, admin: NewAdmin) -> AdminResult<()> {
        let detail = rights(Some(admin.server || admin.terminal), Some(admin.terminal));
        let name = admin.name.clone();
        self.edit_admins(move |db| {
            db.add(&admin.name, &admin.password)?;
            db.set_rights(&admin.name, Some(admin.server), Some(admin.terminal))
        })
        .await?;
        setup::clear(&self.dir);
        audit("admin-add", &name, &detail);
        Ok(())
    }

    /// The first administrator, made at the first login with the code of
    /// `daemun admin setup-code`. A server administrator without the terminal right.
    pub async fn first_admin(&self, code: &str, name: &str, password: &str) -> AdminResult<()> {
        let dir = self.dir.clone();
        let (code, new, pw) = (code.to_string(), name.to_string(), password.to_string());
        // Checked under the lock, so one code makes one administrator.
        self.edit_admins(move |db| {
            if !db.is_empty() {
                return Err(Reason::AdminsExist.into());
            }
            if !setup::matches(&dir, &code) {
                return Err(Reason::SetupCodeWrong.into());
            }
            db.add(&new, &pw)?;
            db.set_rights(&new, Some(true), Some(false))
        })
        .await?;
        setup::clear(&self.dir);
        Ok(())
    }

    pub async fn update_admin(&self, name: &str, patch: AdminPatch) -> AdminResult<()> {
        let mut detail = rights(patch.server, patch.terminal);
        if patch.password.is_some() {
            detail = format!("password {detail}").trim_end().to_string();
        }
        let target = name.to_string();
        self.edit_admins(move |db| {
            if let Some(pw) = &patch.password {
                db.set_password(&target, pw)?;
            }
            db.set_rights(&target, patch.server, patch.terminal)
        })
        .await?;
        audit("admin-update", name, &detail);
        Ok(())
    }

    pub async fn remove_admin(&self, name: &str) -> AdminResult<()> {
        let target = name.to_string();
        self.edit_admins(move |db| db.remove(&target)).await?;
        audit("admin-del", name, "");
        Ok(())
    }

    async fn edit_admins<F>(&self, change: F) -> AdminResult<()>
    where
        F: FnOnce(&mut AdminDb) -> anyhow::Result<()> + Send + 'static,
    {
        let _guard = self.admins_lock.lock().await;
        let path = self.dir.admins_file();
        // Hashing and the file write both block.
        tokio::task::spawn_blocking(move || {
            let mut db = AdminDb::load(&path)?;
            change(&mut db).map_err(AdminError::invalid)?;
            db.save(&path)?;
            Ok(())
        })
        .await
        .map_err(|e| AdminError::Internal(e.to_string().into()))?
    }
}

fn rights(server: Option<bool>, terminal: Option<bool>) -> String {
    [("server", server), ("terminal", terminal)]
        .iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k}={v}")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn audit(op: &str, name: &str, detail: &str) {
    tracing::info!(target: "audit", user = "", peer = "admin", op, path = %name, detail);
}
