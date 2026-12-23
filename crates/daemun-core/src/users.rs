use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::Context;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;
use crate::perm::Perm;
use crate::reason::Reason;
use crate::size::ByteSize;
use crate::sshkey::{self, SshKey};
use crate::vfs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    pub hash: String,
    pub home: PathBuf,
    pub perm: Perm,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    /// May open a shell or run commands over SSH. They run as the service's account
    /// (LocalSystem), so this is as good as administrator rights on the server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shell: bool,
    /// Limit for the home mount (`/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<ByteSize>,
    /// Narrower rights at `/` than `perm`. Never stored: daemun-agent uses it for its empty
    /// root above the exports (§18.4).
    #[serde(skip)]
    pub home_perm: Option<Perm>,
    /// Agents this account may reach with `ssh -J` (names or `*` patterns, §18.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Public keys the account may log in with, as `authorized_keys` lines (§7.2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// The password does not log in; only a key does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub key_only: bool,
    /// Shared folders mounted into this user's tree, besides the home at `/`.
    #[serde(default, rename = "mount", skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<Mount>,
}

impl User {
    /// Whether `blob` (a public key as SSH sends it) is one of the account's.
    pub fn has_key(&self, blob: &[u8]) -> bool {
        self.keys
            .iter()
            .any(|line| SshKey::parse(line).is_ok_and(|k| k.blob == blob))
    }
}

/// A shared folder placed at `path` in one user's tree (docs/DESIGN.md §16.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    /// Where the user sees it, e.g. `/공용`.
    pub path: String,
    pub share: String,
    /// Narrows the share to a folder inside it, e.g. `/alice`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    /// Applied on top of the user's own permissions.
    pub perm: Perm,
}

/// Checks a mount's path and sub-path, returning them in normal form.
pub fn normalize_mount(mount: &Mount) -> anyhow::Result<Mount> {
    let parts = vfs::split(mount.path.as_bytes()).map_err(|_| Reason::InvalidMountPath {
        path: mount.path.clone(),
    })?;
    if parts.is_empty() {
        return Err(Reason::MountAtRoot.into());
    }
    if parts.iter().any(|p| !vfs::valid_local_name(p)) {
        return Err(Reason::InvalidMountPath {
            path: mount.path.clone(),
        }
        .into());
    }
    let sub = match &mount.sub {
        None => None,
        Some(sub) => {
            let parts = vfs::split(sub.as_bytes())
                .map_err(|_| Reason::InvalidSubPath { sub: sub.clone() })?;
            (!parts.is_empty()).then(|| vfs::join(&parts))
        }
    };
    Ok(Mount {
        path: vfs::join(&parts),
        share: mount.share.clone(),
        sub,
        perm: mount.perm,
    })
}

/// Normal form of a user's whole mount list: each valid, no two at the same path.
pub fn normalize_mounts(mounts: &[Mount]) -> anyhow::Result<Vec<Mount>> {
    let mut out: Vec<Mount> = Vec::with_capacity(mounts.len());
    for m in mounts {
        let m = normalize_mount(m)?;
        if out.iter().any(|o| o.path.eq_ignore_ascii_case(&m.path)) {
            return Err(Reason::DuplicateMount { path: m.path }.into());
        }
        out.push(m);
    }
    Ok(out)
}

fn enabled_default() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserDb {
    #[serde(default, rename = "user")]
    users: Vec<User>,
}

/// Argon2id with the OWASP baseline: 19 MiB, 2 passes, 1 lane. CPU only.
fn argon2() -> Argon2<'static> {
    let params = Params::new(19 * 1024, 2, 1, None).expect("static argon2 params are valid");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = argon2()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("hashing password: {e}"))?;
    Ok(hash.to_string())
}

/// Verified against when the user does not exist, so a miss costs as much as a hit.
static DUMMY_HASH: LazyLock<String> =
    LazyLock::new(|| hash_password("daemun-dummy").expect("dummy hash"));

fn verify_hash(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        argon2()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

pub const MIN_PASSWORD_LEN: usize = 10;
/// Fewer different characters than this are a pattern, not a password.
const MIN_DIFFERENT: usize = 5;

/// The rule for new passwords of accounts and console administrators (§7.2): at least 10
/// characters of two kinds (upper case, lower case, digits, others), not a repeated pattern,
/// and without the name. Checked when a password is set, never at login, so older ones go on.
pub fn validate_password(name: &str, password: &str) -> anyhow::Result<()> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(Reason::PasswordTooShort {
            min: MIN_PASSWORD_LEN,
        }
        .into());
    }
    let kinds = [
        password.chars().any(|c| c.is_ascii_uppercase()),
        password.chars().any(|c| c.is_ascii_lowercase()),
        password.chars().any(|c| c.is_ascii_digit()),
        password.chars().any(|c| !c.is_ascii_alphanumeric()),
    ];
    let different: std::collections::HashSet<char> = password.chars().collect();
    if kinds.iter().filter(|k| **k).count() < 2 || different.len() < MIN_DIFFERENT {
        return Err(Reason::PasswordTooSimple.into());
    }
    let (name, lower) = (name.to_ascii_lowercase(), password.to_ascii_lowercase());
    if name.len() >= 3 && lower.contains(&name) {
        return Err(Reason::PasswordHasName.into());
    }
    Ok(())
}

/// Checks the home folder exists and returns its absolute form without the `\\?\` prefix.
pub fn normalize_home(home: &Path) -> anyhow::Result<PathBuf> {
    if !home.is_dir() {
        return Err(Reason::FolderMissing {
            path: home.display().to_string(),
        }
        .into());
    }
    let abs = std::fs::canonicalize(home)?;
    Ok(PathBuf::from(
        abs.to_string_lossy().trim_start_matches(r"\\?\"),
    ))
}

pub fn validate_name(name: &str) -> anyhow::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !ok {
        return Err(Reason::InvalidUserName.into());
    }
    Ok(())
}

/// A name a client sent, cut short for the audit log. Real names fit in 32 bytes, but a failed
/// login can carry anything, and every attempt is written down.
pub fn log_name(name: &str) -> &str {
    const MAX_CHARS: usize = 64;
    name.char_indices()
        .nth(MAX_CHARS)
        .map_or(name, |(i, _)| &name[..i])
}

impl UserDb {
    /// A list built in memory, names unchecked (daemun-agent's identities, §18.3).
    pub fn from_users(users: Vec<User>) -> Self {
        Self { users }
    }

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

    pub fn users(&self) -> &[User] {
        &self.users
    }

    pub fn get(&self, name: &str) -> Option<&User> {
        self.users
            .iter()
            .find(|u| u.name.eq_ignore_ascii_case(name))
    }

    pub fn add(
        &mut self,
        name: &str,
        password: &str,
        home: PathBuf,
        perm: Perm,
    ) -> anyhow::Result<()> {
        validate_name(name)?;
        if self.get(name).is_some() {
            return Err(Reason::UserExists { name: name.into() }.into());
        }
        self.users.push(User {
            name: name.to_string(),
            hash: hash_password(password)?,
            home,
            perm,
            enabled: true,
            shell: false,
            agents: Vec::new(),
            keys: Vec::new(),
            key_only: false,
            home_perm: None,
            quota: None,
            mounts: Vec::new(),
        });
        Ok(())
    }

    pub fn set_password(&mut self, name: &str, password: &str) -> anyhow::Result<()> {
        let hash = hash_password(password)?;
        let user = self.get_mut(name)?;
        user.hash = hash;
        Ok(())
    }

    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> anyhow::Result<()> {
        self.get_mut(name)?.enabled = enabled;
        Ok(())
    }

    pub fn set_home(&mut self, name: &str, home: PathBuf) -> anyhow::Result<()> {
        self.get_mut(name)?.home = home;
        Ok(())
    }

    pub fn set_shell(&mut self, name: &str, shell: bool) -> anyhow::Result<()> {
        self.get_mut(name)?.shell = shell;
        Ok(())
    }

    /// Replaces the account's public keys. One that logs in with keys only needs one.
    pub fn set_keys(&mut self, name: &str, lines: &[String]) -> anyhow::Result<()> {
        let keys = sshkey::normalize(lines)?;
        let user = self.get_mut(name)?;
        if user.key_only && keys.is_empty() {
            return Err(Reason::KeyOnlyNeedsKey.into());
        }
        user.keys = keys;
        Ok(())
    }

    pub fn set_key_only(&mut self, name: &str, key_only: bool) -> anyhow::Result<()> {
        let user = self.get_mut(name)?;
        if key_only && user.keys.is_empty() {
            return Err(Reason::KeyOnlyNeedsKey.into());
        }
        user.key_only = key_only;
        Ok(())
    }

    pub fn set_perm(&mut self, name: &str, perm: Perm) -> anyhow::Result<()> {
        self.get_mut(name)?.perm = perm;
        Ok(())
    }

    pub fn set_quota(&mut self, name: &str, quota: Option<ByteSize>) -> anyhow::Result<()> {
        self.get_mut(name)?.quota = quota;
        Ok(())
    }

    /// Replaces the user's mounts. Share names are checked by the caller, who knows the shares.
    /// Agents the account may reach with `ssh -J` (names or `*` patterns).
    pub fn set_agents(&mut self, name: &str, patterns: &[String]) -> anyhow::Result<()> {
        for p in patterns {
            crate::agents::validate_pattern(p)?;
        }
        self.get_mut(name)?.agents = patterns.to_vec();
        Ok(())
    }

    pub fn set_mounts(&mut self, name: &str, mounts: &[Mount]) -> anyhow::Result<()> {
        let mounts = normalize_mounts(mounts)?;
        self.get_mut(name)?.mounts = mounts;
        Ok(())
    }

    /// Drops every mount of `share` (used when the share is deleted with `--force`).
    pub fn unmount_share(&mut self, share: &str) -> usize {
        let mut n = 0;
        for u in &mut self.users {
            let before = u.mounts.len();
            u.mounts.retain(|m| !m.share.eq_ignore_ascii_case(share));
            n += before - u.mounts.len();
        }
        n
    }

    pub fn remove(&mut self, name: &str) -> anyhow::Result<()> {
        let before = self.users.len();
        self.users.retain(|u| !u.name.eq_ignore_ascii_case(name));
        if self.users.len() == before {
            return Err(Reason::UserNotFound { name: name.into() }.into());
        }
        Ok(())
    }

    fn get_mut(&mut self, name: &str) -> anyhow::Result<&mut User> {
        self.users
            .iter_mut()
            .find(|u| u.name.eq_ignore_ascii_case(name))
            .with_context(|| format!("no such user '{name}'"))
    }

    /// Returns the user if the password matches, the account is enabled and may use one.
    /// CPU-heavy (Argon2): call from a blocking thread.
    pub fn verify(&self, name: &str, password: &str) -> Option<&User> {
        match self.get(name) {
            Some(user) => (verify_hash(&user.hash, password) && user.enabled && !user.key_only)
                .then_some(user),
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
    fn log_names_are_cut_on_a_character() {
        assert_eq!(log_name("alice"), "alice");
        assert_eq!(log_name(&"x".repeat(10_000)), "x".repeat(64));
        assert_eq!(log_name(&"가".repeat(100)), "가".repeat(64));
    }

    #[test]
    fn add_verify_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("users.toml");
        let mut db = UserDb::default();
        db.add("alice", "s3cret", dir.path().into(), Perm::ALL)
            .unwrap();
        db.save(&path).unwrap();

        let db = UserDb::load(&path).unwrap();
        assert!(db.verify("alice", "s3cret").is_some());
        assert!(db.verify("ALICE", "s3cret").is_some());
        assert!(db.verify("alice", "wrong").is_none());
        assert!(db.verify("bob", "s3cret").is_none());
    }

    #[test]
    fn disabled_user_cannot_log_in() {
        let mut db = UserDb::default();
        db.add("alice", "pw", PathBuf::from("."), Perm::ALL)
            .unwrap();
        db.set_enabled("alice", false).unwrap();
        assert!(db.verify("alice", "pw").is_none());
    }

    #[test]
    fn new_passwords_need_length_kinds_and_no_name() {
        let ok = |p: &str| validate_password("alice", p).is_ok();
        for good in ["correct horse", "Tr0ub4dor&3x", "비밀번호는열글자넘게a"] {
            assert!(ok(good), "{good}");
        }
        for bad in [
            "short-1",
            "alllowercase",
            "1234567890",
            "a1a1a1a1a1a1",
            "my-ALICE-2026",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        assert!(validate_password("al", "always-2026").is_ok());
    }

    #[test]
    fn an_account_with_keys_only_refuses_its_password() {
        const KEY: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
        let mut db = UserDb::default();
        db.add("alice", "pw", PathBuf::from("."), Perm::ALL)
            .unwrap();
        assert!(db.set_key_only("alice", true).is_err(), "no key yet");
        db.set_keys("alice", &[KEY.into()]).unwrap();
        assert!(db.verify("alice", "pw").is_some());
        db.set_key_only("alice", true).unwrap();
        assert!(db.verify("alice", "pw").is_none());
        assert!(
            db.set_keys("alice", &[]).is_err(),
            "it would lock itself out"
        );
        let blob = SshKey::parse(KEY).unwrap().blob;
        assert!(db.get("alice").unwrap().has_key(&blob));
        assert!(!db.get("alice").unwrap().has_key(&blob[1..]));
    }

    #[test]
    fn mounts_round_trip_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("users.toml");
        let mut db = UserDb::default();
        db.add("alice", "pw", dir.path().into(), Perm::ALL).unwrap();
        let m = |p: &str| Mount {
            path: p.into(),
            share: "pub".into(),
            sub: Some("x/../alice/".into()),
            perm: "r".parse().unwrap(),
        };
        db.set_mounts("alice", &[m("공용/")]).unwrap();
        db.set_quota("alice", Some(ByteSize(10 << 30))).unwrap();
        db.save(&path).unwrap();
        let back = UserDb::load(&path).unwrap();
        let u = back.get("alice").unwrap();
        assert_eq!(u.mounts[0].path, "/공용");
        assert_eq!(u.mounts[0].sub.as_deref(), Some("/alice"));
        assert_eq!(u.quota, Some(ByteSize(10 << 30)));

        assert!(db.set_mounts("alice", &[m("/")]).is_err());
        assert!(db.set_mounts("alice", &[m("/a"), m("/A")]).is_err());
        assert!(db.set_mounts("alice", &[m("/CON")]).is_err());
        assert_eq!(db.unmount_share("PUB"), 1);
    }

    #[test]
    fn users_toml_from_before_mounts_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("users.toml");
        std::fs::write(
            &path,
            "[[user]]\nname = \"bob\"\nhash = \"x\"\nhome = 'D:\\sftp\\bob'\nperm = \"rw\"\nenabled = true\n",
        )
        .unwrap();
        let db = UserDb::load(&path).unwrap();
        let u = db.get("bob").unwrap();
        assert!(u.mounts.is_empty());
        assert_eq!(u.quota, None);
        // Saving it back adds nothing for the features it does not use.
        db.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("mount") && !text.contains("quota"), "{text}");
    }

    #[test]
    fn rejects_bad_names_and_duplicates() {
        let mut db = UserDb::default();
        assert!(db.add("a b", "pw", PathBuf::from("."), Perm::ALL).is_err());
        db.add("alice", "pw", PathBuf::from("."), Perm::ALL)
            .unwrap();
        assert!(
            db.add("Alice", "pw", PathBuf::from("."), Perm::ALL)
                .is_err()
        );
    }
}
