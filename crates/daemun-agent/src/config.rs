//! The agent's data folder and `agent.toml` (docs/DESIGN.md §18.2, §18.3).

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use daemun_core::agents::{Export, Hello, validate_export_name};
use daemun_core::fsutil::write_atomic;
use daemun_core::perm::Perm;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct AgentDir(PathBuf);

impl AgentDir {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// `%ProgramData%\DaemunAgent`.
    #[cfg(windows)]
    pub fn system_default() -> Self {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Self(base.join("DaemunAgent"))
    }

    /// `/Library/Application Support/DaemunAgent` on macOS.
    #[cfg(target_os = "macos")]
    pub fn system_default() -> Self {
        Self(PathBuf::from("/Library/Application Support/DaemunAgent"))
    }

    /// `/var/lib/daemun-agent` on Linux and other Unix systems.
    #[cfg(all(not(windows), not(target_os = "macos")))]
    pub fn system_default() -> Self {
        Self(PathBuf::from("/var/lib/daemun-agent"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
    pub fn config_file(&self) -> PathBuf {
        self.0.join("agent.toml")
    }
    /// The key the agent logs in to Daemun with.
    pub fn identity_key(&self) -> PathBuf {
        self.0.join("keys").join("identity_ed25519")
    }
    /// The inner SSH server's key, pinned by Daemun at enrollment.
    pub fn host_key(&self) -> PathBuf {
        self.0.join("keys").join("ssh_host_ed25519_key")
    }
    /// The empty folder shown at `/`, above the exports.
    pub fn root(&self) -> PathBuf {
        self.0.join("root")
    }
    /// Written each time the tunnel comes up; the update helper waits for it (§22).
    pub fn tunnel_file(&self) -> PathBuf {
        self.0.join("tunnel.json")
    }
    pub fn update_dir(&self) -> PathBuf {
        self.0.join("update")
    }
    pub fn log_dir(&self) -> PathBuf {
        self.0.join("logs")
    }
}

/// A folder this server offers, set by its administrator: the final limit of what Daemun
/// can reach here (§18.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportDir {
    pub name: String,
    pub path: PathBuf,
    pub perm: Perm,
}

impl ExportDir {
    /// `name=path[:perm]`, e.g. `data=D:\data:rw`. Without a permission it is read-only.
    pub fn parse(arg: &str) -> anyhow::Result<Self> {
        let (name, rest) = arg
            .split_once('=')
            .with_context(|| format!("'{arg}' is not name=path[:perm]"))?;
        // `D:\data` has a colon of its own: a suffix counts only if it is all r/w/d/m and
        // something path-like is left before it.
        let (path, perm) = match rest.rsplit_once(':') {
            Some((p, perm))
                if p.len() > 1 && !perm.is_empty() && perm.chars().all(|c| "rwdm".contains(c)) =>
            {
                (p, perm.parse().map_err(anyhow::Error::msg)?)
            }
            _ => (
                rest,
                Perm {
                    read: true,
                    ..Perm::default()
                },
            ),
        };
        let e = ExportDir {
            name: name.trim().to_string(),
            path: PathBuf::from(path.trim()),
            perm,
        };
        e.check()?;
        Ok(e)
    }

    pub fn check(&self) -> anyhow::Result<()> {
        validate_export_name(&self.name)?;
        if !self.perm.read {
            bail!("export '{}' must allow reading (r)", self.name);
        }
        if !self.path.is_dir() {
            bail!(
                "export '{}': {} is not a folder",
                self.name,
                self.path.display()
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// The name Daemun knows this agent by (`agent:<name>`).
    pub name: String,
    /// Daemun's address and SSH port.
    pub server: String,
    pub port: u16,
    /// `SHA256:...` of Daemun's host key, from the token: no other server is trusted.
    pub server_key: String,
    /// Allow shells and commands (as LocalSystem) for accounts Daemun lets through.
    #[serde(default)]
    pub shell: bool,
    #[serde(default, rename = "export")]
    pub exports: Vec<ExportDir>,
}

impl AgentConfig {
    pub fn load(dir: &AgentDir) -> anyhow::Result<Self> {
        let path = dir.config_file();
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "reading {} (enroll first: daemun-agent enroll <token> --export ...)",
                path.display()
            )
        })?;
        let cfg: Self =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.check()?;
        Ok(cfg)
    }

    pub fn save(&self, dir: &AgentDir) -> anyhow::Result<()> {
        write_atomic(&dir.config_file(), toml::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }

    pub fn check(&self) -> anyhow::Result<()> {
        daemun_core::agents::validate_name(&self.name)?;
        let mut seen = Vec::new();
        for e in &self.exports {
            validate_export_name(&e.name)?;
            if seen.contains(&e.name.to_lowercase()) {
                bail!("two exports named '{}'", e.name);
            }
            seen.push(e.name.to_lowercase());
        }
        Ok(())
    }

    /// What the agent reports to Daemun on each connection.
    pub fn hello(&self) -> Hello {
        Hello {
            version: env!("CARGO_PKG_VERSION").into(),
            exports: self
                .exports
                .iter()
                .map(|e| Export {
                    name: e.name.clone(),
                    perm: e.perm,
                })
                .collect(),
            shell: self.shell,
            direct_sftp: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_args() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().display().to_string();
        let e = ExportDir::parse(&format!("data={p}:rw")).unwrap();
        assert_eq!(
            (e.name.as_str(), e.perm.to_string().as_str()),
            ("data", "rw")
        );
        assert_eq!(e.path, dir.path());
        let e = ExportDir::parse(&format!("logs={p}")).unwrap();
        assert_eq!(e.perm.to_string(), "r");
        assert!(ExportDir::parse("x").is_err());
        assert!(ExportDir::parse(&format!(".hidden={p}")).is_err());
        assert!(ExportDir::parse("data=/no/such/folder:r").is_err());
        assert!(
            ExportDir::parse(&format!("data={p}:w")).is_err(),
            "must read"
        );
    }
}
