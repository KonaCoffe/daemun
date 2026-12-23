//! Shared folders (`shares.toml`): storage locations defined once by an administrator
//! and mounted into users' trees (docs/DESIGN.md §16).

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;
use crate::reason::Reason;
use crate::remote::{AgentShare, FtpShare, FtpTls, Opts, SftpShare};
use crate::secret::Secret;
use crate::size::ByteSize;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShareKind {
    /// A folder on this machine or a UNC path.
    Local { path: PathBuf },
    /// A remote FTP or FTPS server (§16.6).
    Ftp(Opts<FtpShare>),
    /// A remote SFTP server (§16.7).
    Sftp(Opts<SftpShare>),
    /// A folder exported by an enrolled agent (§19).
    Agent(Opts<AgentShare>),
}

impl ShareKind {
    pub fn describe(&self) -> String {
        match self {
            ShareKind::Local { path } => path.display().to_string(),
            ShareKind::Ftp(f) => {
                let scheme = match f.tls {
                    FtpTls::None | FtpTls::ExplicitIfAvailable => "ftp",
                    FtpTls::Explicit => "ftpes",
                    FtpTls::Implicit => "ftps",
                };
                format!("{scheme}://{}@{}:{}{}", f.user, f.host, f.port(), f.root)
            }
            ShareKind::Sftp(f) => format!("sftp://{}@{}:{}{}", f.user, f.host, f.port, f.root),
            ShareKind::Agent(a) => format!("agent://{}{}", a.agent, a.base()),
        }
    }

    pub fn is_remote(&self) -> bool {
        !matches!(self, ShareKind::Local { .. })
    }

    fn secrets_mut(&mut self) -> Vec<&mut Option<Secret>> {
        match self {
            ShareKind::Local { .. } | ShareKind::Agent(_) => vec![],
            ShareKind::Ftp(f) => vec![&mut f.0.password],
            ShareKind::Sftp(f) => {
                let f = &mut f.0;
                vec![&mut f.password, &mut f.key, &mut f.key_passphrase]
            }
        }
    }

    fn has_plain_secret(&self) -> bool {
        self.clone()
            .secrets_mut()
            .into_iter()
            .any(|s| s.as_ref().is_some_and(|s| !s.is_sealed()))
    }

    /// Seals typed passwords and keys before the share is written (§16.9).
    pub fn seal_secrets(&mut self) -> anyhow::Result<()> {
        for s in self.secrets_mut().into_iter().flatten() {
            s.seal()?;
        }
        Ok(())
    }

    /// A copy without passwords or keys, for anything shown to an administrator, and
    /// whether a password and a key are set.
    pub fn redacted(&self) -> (ShareKind, bool, bool) {
        let mut copy = self.clone();
        let (password, key) = match self {
            ShareKind::Local { .. } | ShareKind::Agent(_) => (false, false),
            ShareKind::Ftp(f) => (f.password.is_some(), false),
            ShareKind::Sftp(f) => (f.password.is_some(), f.key.is_some()),
        };
        for s in copy.secrets_mut() {
            *s = None;
        }
        (copy, password, key)
    }

    /// Keeps the passwords and keys of `old` that this (edited) copy leaves out, so an edit
    /// need not repeat them.
    pub fn keep_secrets_from(&mut self, old: &ShareKind) {
        let mut old = old.clone();
        if std::mem::discriminant(self) != std::mem::discriminant(&old) {
            return;
        }
        for (new, old) in self.secrets_mut().into_iter().zip(old.secrets_mut()) {
            if new.is_none() {
                *new = old.take();
            }
        }
    }

    /// Trusts a fingerprint: the host key of an SFTP share, or the certificate of an FTPS
    /// share, which replaces its `ca` (a share has one or the other).
    pub fn trust(&mut self, fingerprint: &str) -> anyhow::Result<()> {
        let fingerprint = fingerprint.trim();
        if fingerprint.is_empty() {
            bail!("give the fingerprint `share test` showed");
        }
        let mut table = toml::Table::new();
        match self {
            ShareKind::Sftp(f) => {
                table.insert("host_key".into(), fingerprint.into());
                f.0 = f.with(&table).map_err(anyhow::Error::msg)?.0;
            }
            ShareKind::Ftp(f) => {
                table.insert("pin_sha256".into(), fingerprint.into());
                table.insert("ca".into(), "".into());
                f.0 = f.with(&table).map_err(anyhow::Error::msg)?.0;
            }
            _ => bail!("only SFTP and FTPS shares have a key or certificate to trust"),
        }
        Ok(())
    }

    /// Sets typed passwords and keys; they are sealed when the share is saved.
    pub fn set_secrets(
        &mut self,
        password: Option<String>,
        key: Option<String>,
        key_passphrase: Option<String>,
    ) -> anyhow::Result<()> {
        use crate::secret::Secret;
        match self {
            ShareKind::Local { .. } | ShareKind::Agent(_) => {
                if password.is_some() || key.is_some() || key_passphrase.is_some() {
                    bail!("a local or agent share has no password or key");
                }
            }
            ShareKind::Ftp(f) => {
                if key.is_some() || key_passphrase.is_some() {
                    bail!("an FTP share logs in with a password, not a key");
                }
                if let Some(p) = password {
                    f.0.password = Some(Secret::Plain(p));
                }
            }
            ShareKind::Sftp(f) => {
                let f = &mut f.0;
                if let Some(p) = password {
                    f.password = Some(Secret::Plain(p));
                }
                if let Some(k) = key {
                    // Read it now, so a bad key is refused before it is saved.
                    if !k.contains("PRIVATE KEY") {
                        bail!("the key is not an OpenSSH private key file");
                    }
                    f.key = Some(Secret::Plain(k));
                }
                if let Some(p) = key_passphrase {
                    f.key_passphrase = Some(Secret::Plain(p));
                }
            }
        }
        Ok(())
    }

    /// Applies option changes (`--opt key=value`, or a PATCH body) to a remote share.
    /// Passwords and keys can only be cleared here (an empty value); they are set with
    /// [`ShareKind::set_secrets`], so they never travel or show as options.
    pub fn with_opts(&self, changes: &toml::Table) -> anyhow::Result<ShareKind> {
        for k in ["password", "key", "key_passphrase"] {
            if changes.get(k).is_some_and(|v| v.as_str() != Some("")) {
                bail!("set '{k}' with its own option (--password, --key-file), not as an option");
            }
        }
        Ok(match self {
            ShareKind::Local { .. } => bail!("a local share has no options; use --path"),
            ShareKind::Ftp(f) => ShareKind::Ftp(f.with(changes).map_err(anyhow::Error::msg)?),
            ShareKind::Sftp(f) => ShareKind::Sftp(f.with(changes).map_err(anyhow::Error::msg)?),
            ShareKind::Agent(a) => ShareKind::Agent(a.with(changes).map_err(anyhow::Error::msg)?),
        })
    }

    /// Changes whenever anything that reaches the remote server changes (address, account,
    /// sealed secrets, options), so open handles on the old settings are dropped.
    pub fn fingerprint(&self) -> String {
        use std::hash::{Hash, Hasher};
        let text = toml::to_string(self).unwrap_or_default();
        let mut h = std::hash::DefaultHasher::new();
        text.hash(&mut h);
        format!("{:016x}", h.finish())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Share {
    pub name: String,
    #[serde(flatten)]
    pub kind: ShareKind,
    /// Limit for the whole share, shared by everyone who mounts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<ByteSize>,
    /// Lets users create symbolic links inside this share (to targets in the same mount).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_symlink_create: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShareDb {
    #[serde(default, rename = "share")]
    shares: Vec<Share>,
}

impl Share {
    /// Rules that join the share's own fields.
    pub fn check(&self) -> anyhow::Result<()> {
        validate_share_name(&self.name)?;
        if self.kind.is_remote() {
            if self.quota.is_some() {
                bail!("space limits are for local shares only");
            }
            if self.allow_symlink_create {
                bail!("allow_symlink_create is for local shares only");
            }
        }
        Ok(())
    }
}

pub fn validate_share_name(name: &str) -> anyhow::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !ok {
        return Err(Reason::InvalidShareName.into());
    }
    Ok(())
}

impl ShareDb {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut db: Self =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        for s in &db.shares {
            s.check()?;
        }
        // A password typed into the file by hand is sealed now, and the file rewritten, so
        // plaintext does not stay on disk.
        if db.shares.iter().any(|s| s.kind.has_plain_secret()) {
            db.save(path)?;
        }
        Ok(db)
    }

    /// Seals any typed secrets, then writes the file.
    pub fn save(&mut self, path: &Path) -> anyhow::Result<()> {
        for s in &mut self.shares {
            s.kind.seal_secrets()?;
        }
        write_atomic(path, toml::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }

    pub fn shares(&self) -> &[Share] {
        &self.shares
    }

    pub fn get(&self, name: &str) -> Option<&Share> {
        self.shares
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    pub fn get_mut(&mut self, name: &str) -> anyhow::Result<&mut Share> {
        self.shares
            .iter_mut()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .with_context(|| format!("no such share '{name}'"))
    }

    pub fn add(&mut self, share: Share) -> anyhow::Result<()> {
        share.check()?;
        if self.get(&share.name).is_some() {
            return Err(Reason::ShareExists {
                name: share.name.clone(),
            }
            .into());
        }
        self.shares.push(share);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> anyhow::Result<()> {
        let before = self.shares.len();
        self.shares.retain(|s| !s.name.eq_ignore_ascii_case(name));
        if self.shares.len() == before {
            return Err(Reason::ShareNotFound { name: name.into() }.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shares.toml");
        let mut db = ShareDb::default();
        db.add(Share {
            name: "pub".into(),
            kind: ShareKind::Local {
                path: r"D:\pub".into(),
            },
            quota: Some(ByteSize(200 << 30)),
            allow_symlink_create: false,
        })
        .unwrap();
        let ftp = r#"
[[share]]
name = "equip-a"
kind = "ftp"
host = "10.0.5.20"
encoding = "cp949"
passive_host = "reply"
"#;
        let remote: ShareDb = toml::from_str(ftp).unwrap();
        db.add(remote.shares()[0].clone()).unwrap();
        db.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("kind = \"local\""), "{text}");
        assert!(text.contains("quota = \"200GB\""), "{text}");
        assert!(text.contains("passive_host = \"reply\""), "{text}");
        assert!(
            !text.contains("max_connections"),
            "defaults are not written: {text}"
        );
        let back = ShareDb::load(&path).unwrap();
        assert_eq!(back.shares(), db.shares());
        assert!(db.get("PUB").is_some());
        assert!(
            db.add(Share {
                name: "Pub".into(),
                ..db.shares()[0].clone()
            })
            .is_err()
        );
    }

    #[test]
    fn remote_shares_refuse_quota_and_unknown_keys() {
        let bad = r#"
[[share]]
name = "x"
kind = "ftp"
host = "h"
quota = "1GB"
"#;
        let db: ShareDb = toml::from_str(bad).unwrap();
        assert!(db.shares()[0].check().is_err());
        let unknown =
            "[[share]]\nname = \"x\"\nkind = \"sftp\"\nhost = \"h\"\nuser = \"u\"\nport_typo = 1\n";
        assert!(toml::from_str::<ShareDb>(unknown).is_err());
    }

    #[test]
    fn secrets_are_sealed_on_save_and_hidden_from_views() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shares.toml");
        let mut db: ShareDb = toml::from_str(
            "[[share]]\nname = \"b\"\nkind = \"sftp\"\nhost = \"h\"\nuser = \"u\"\npassword = \"pa55-word\"\n",
        )
        .unwrap();
        db.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("pa55-word") && text.contains("dpapi:"),
            "{text}"
        );
        let back = ShareDb::load(&path).unwrap();
        let ShareKind::Sftp(f) = &back.shares()[0].kind else {
            panic!()
        };
        assert_eq!(f.password.as_ref().unwrap().reveal().unwrap(), "pa55-word");
        let (view, has_pw, has_key) = back.shares()[0].kind.redacted();
        assert!(has_pw && !has_key);
        let json = serde_json::to_string(&view).unwrap();
        assert!(
            !json.contains("dpapi") && !json.contains("password"),
            "{json}"
        );
        assert!(!format!("{:?}", back.shares()[0]).contains("pa55"));

        // Saving again keeps the sealed value, so open files on the share survive edits of
        // other shares.
        let before = back.shares()[0].kind.fingerprint();
        let mut again = back;
        again.save(&path).unwrap();
        assert_eq!(
            ShareDb::load(&path).unwrap().shares()[0].kind.fingerprint(),
            before
        );
    }

    #[test]
    fn agent_shares() {
        let text = "[[share]]\nname = \"srv01-data\"\nkind = \"agent\"\nagent = \"srv01\"\nexport = \"data\"\nroot = \"/sub\"\n";
        let db: ShareDb = toml::from_str(text).unwrap();
        let s = &db.shares()[0];
        s.check().unwrap();
        let ShareKind::Agent(a) = &s.kind else {
            panic!()
        };
        assert_eq!(a.base(), "/data/sub");
        assert_eq!(s.kind.describe(), "agent://srv01/data/sub");
        let written = toml::to_string(&db).unwrap();
        assert!(!written.contains("retries"), "{written}");
        let bad = text.replace("/sub", "/../x");
        assert!(toml::from_str::<ShareDb>(&bad).is_err());
        let mut kind = s.kind.clone();
        assert!(kind.set_secrets(Some("x".into()), None, None).is_err());
    }

    #[test]
    fn hand_typed_password_is_sealed_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shares.toml");
        std::fs::write(
            &path,
            "[[share]]\nname = \"f\"\nkind = \"ftp\"\nhost = \"h\"\npassword = \"typed-in\"\n",
        )
        .unwrap();
        let db = ShareDb::load(&path).unwrap();
        assert!(!db.shares()[0].kind.has_plain_secret());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("typed-in") && text.contains("dpapi:"),
            "{text}"
        );
    }
}
