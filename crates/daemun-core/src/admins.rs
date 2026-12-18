//! Web console administrators in `admins.toml`, separate from SFTP accounts
//! (docs/DESIGN.md §12.4). M5 owns this file.

use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, bail};
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordVerifier};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;
use crate::users::{hash_password, validate_name};

pub const MIN_PASSWORD_LEN: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Admin {
    pub name: String,
    pub hash: String,
    /// May open the web console terminal (docs/DESIGN.md §24). Off unless granted: the
    /// shell runs as the service account, so this is a server administrator's right.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminDb {
    #[serde(default, rename = "admin")]
    admins: Vec<Admin>,
}

/// Verified against when the admin does not exist, so a miss costs as much as a hit.
static DUMMY_HASH: LazyLock<String> =
    LazyLock::new(|| hash_password("daemun-dummy-admin").expect("dummy hash"));

/// Argon2 takes its parameters from the PHC string, so the default instance verifies any hash.
fn verify_hash(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

pub fn validate_password(password: &str) -> anyhow::Result<()> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        bail!("password must be at least {MIN_PASSWORD_LEN} characters");
    }
    Ok(())
}

impl AdminDb {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        write_atomic(path, toml::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }

    pub fn admins(&self) -> &[Admin] {
        &self.admins
    }

    pub fn is_empty(&self) -> bool {
        self.admins.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&Admin> {
        self.admins
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
    }

    pub fn add(&mut self, name: &str, password: &str) -> anyhow::Result<()> {
        validate_name(name)?;
        validate_password(password)?;
        if self.get(name).is_some() {
            bail!("admin '{name}' already exists");
        }
        self.admins.push(Admin {
            name: name.to_string(),
            hash: hash_password(password)?,
            terminal: false,
        });
        Ok(())
    }

    pub fn set_terminal(&mut self, name: &str, allowed: bool) -> anyhow::Result<()> {
        self.admins
            .iter_mut()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .with_context(|| format!("no such admin '{name}'"))?
            .terminal = allowed;
        Ok(())
    }

    pub fn set_password(&mut self, name: &str, password: &str) -> anyhow::Result<()> {
        validate_password(password)?;
        let hash = hash_password(password)?;
        self.admins
            .iter_mut()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .with_context(|| format!("no such admin '{name}'"))?
            .hash = hash;
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> anyhow::Result<()> {
        let before = self.admins.len();
        self.admins.retain(|a| !a.name.eq_ignore_ascii_case(name));
        if self.admins.len() == before {
            bail!("no such admin '{name}'");
        }
        Ok(())
    }

    /// Returns the admin if the password matches. CPU-heavy (Argon2): call from a blocking thread.
    pub fn verify(&self, name: &str, password: &str) -> Option<&Admin> {
        match self.get(name) {
            Some(admin) => verify_hash(&admin.hash, password).then_some(admin),
            None => {
                verify_hash(&DUMMY_HASH, password);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_verify_persist_remove() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("admins.toml");
        let mut db = AdminDb::default();
        db.add("root", "correct horse").unwrap();
        db.save(&path).unwrap();

        let mut db = AdminDb::load(&path).unwrap();
        assert_eq!(db.verify("ROOT", "correct horse").unwrap().name, "root");
        assert!(db.verify("root", "wrong pass").is_none());
        assert!(db.verify("nobody", "correct horse").is_none());

        db.set_password("root", "battery staple").unwrap();
        assert!(db.verify("root", "battery staple").is_some());
        db.remove("root").unwrap();
        assert!(db.is_empty());
    }

    #[test]
    fn rejects_short_passwords_bad_names_and_duplicates() {
        let mut db = AdminDb::default();
        assert!(db.add("root", "short").is_err());
        assert!(db.add("a b", "long enough").is_err());
        db.add("root", "long enough").unwrap();
        assert!(db.add("Root", "long enough").is_err());
    }

    #[test]
    fn terminal_right_is_off_by_default_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("admins.toml");
        // A file written before M15 has no `terminal` field.
        std::fs::write(&path, "[[admin]]\nname = \"root\"\nhash = \"x\"\n").unwrap();
        let mut db = AdminDb::load(&path).unwrap();
        assert!(!db.get("root").unwrap().terminal);
        db.set_terminal("ROOT", true).unwrap();
        db.save(&path).unwrap();
        assert!(AdminDb::load(&path).unwrap().get("root").unwrap().terminal);
        assert!(db.set_terminal("nobody", true).is_err());
    }

    #[test]
    fn missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            AdminDb::load(&dir.path().join("admins.toml"))
                .unwrap()
                .is_empty()
        );
    }
}
