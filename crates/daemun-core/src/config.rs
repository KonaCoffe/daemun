use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub firewall: FirewallConfig,
    pub web: WebConfig,
    pub retention: RetentionConfig,
}

/// How long and how much of the audit log and the server log files is kept (§7.1). The
/// server removes older files at start, every hour and when this changes; 0 means no
/// limit. Changed at run time with `daemun log retention` or the web console.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionConfig {
    /// Days of audit files kept.
    pub audit_days: u32,
    /// Audit files kept in all, in MB: the oldest days go first, today's file never.
    pub audit_max_mb: u32,
    /// Days of server log files kept.
    pub log_days: u32,
    /// Server log files kept in all, in MB, the same way.
    pub log_max_mb: u32,
    /// Size of one server log file, in MB: past it the day goes on in the next file
    /// (`daemun.YYYY-MM-DD.1.log`, ...), so old parts can be removed by `log_max_mb`.
    pub log_file_max_mb: u32,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            audit_days: 365,
            audit_max_mb: 4096,
            log_days: 30,
            log_max_mb: 2048,
            log_file_max_mb: 100,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FirewallConfig {
    /// Keep a Windows Firewall rule for daemun.exe in step with the port.
    pub manage: bool,
    pub rule_name: String,
    /// `any`, or addresses/ranges allowed to connect, comma-separated.
    pub remote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub enabled: bool,
    /// Loopback by default. Any other address requires `tls_cert` and `tls_key`.
    pub listen: String,
    pub tls_cert: Option<std::path::PathBuf>,
    pub tls_key: Option<std::path::PathBuf>,
    pub session_ttl_secs: u64,
}

impl Default for FirewallConfig {
    fn default() -> Self {
        Self {
            manage: true,
            rule_name: "Daemun SSH".into(),
            remote: "any".into(),
        }
    }
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: "127.0.0.1:8022".into(),
            tls_cert: None,
            tls_key: None,
            session_ttl_secs: 8 * 3600,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub listen_addr: String,
    pub port: u16,
    /// Seconds of inactivity before a session is closed. 0 disables.
    pub idle_timeout_secs: u64,
    /// Connections open at once, logged in or not. 0 = no limit.
    pub max_connections: usize,
    /// Connections open at once from one address. 0 = no limit.
    pub max_connections_per_ip: usize,
    /// Seconds a connection has to log in before it is dropped.
    pub login_timeout_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    pub max_attempts_per_conn: usize,
    /// Failed logins one address may make within `failure_window_secs`; after that its
    /// logins are refused unheard until the window has passed. 0 disables.
    pub max_failures_per_ip: usize,
    pub failure_window_secs: u64,
    /// Concurrent Argon2 verifications. 0 = half the CPU cores (at least 1).
    pub hash_concurrency: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: "0.0.0.0".into(),
            port: 2222,
            idle_timeout_secs: 900,
            max_connections: 512,
            max_connections_per_ip: 32,
            login_timeout_secs: 60,
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            max_attempts_per_conn: 3,
            max_failures_per_ip: 20,
            failure_window_secs: 600,
            hash_concurrency: 0,
        }
    }
}

impl AuthConfig {
    pub fn effective_hash_concurrency(&self) -> usize {
        if self.hash_concurrency > 0 {
            return self.hash_concurrency;
        }
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2);
        (cores / 2).max(1)
    }
}

/// Where Daemun keeps its config, accounts and host keys.
#[derive(Debug, Clone)]
pub struct DataDir(PathBuf);

impl DataDir {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// `%ProgramData%\Daemun`, falling back to `C:\ProgramData\Daemun`.
    #[cfg(windows)]
    pub fn system_default() -> Self {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Self(base.join("Daemun"))
    }

    /// `/Library/Application Support/Daemun` on macOS.
    #[cfg(target_os = "macos")]
    pub fn system_default() -> Self {
        Self(PathBuf::from("/Library/Application Support/Daemun"))
    }

    /// `/var/lib/daemun` on Linux and other Unix systems.
    #[cfg(all(not(windows), not(target_os = "macos")))]
    pub fn system_default() -> Self {
        Self(PathBuf::from("/var/lib/daemun"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
    pub fn config_file(&self) -> PathBuf {
        self.0.join("config.toml")
    }
    pub fn users_file(&self) -> PathBuf {
        self.0.join("users.toml")
    }
    pub fn host_key_file(&self) -> PathBuf {
        self.0.join("hostkeys").join("ssh_host_ed25519_key")
    }
    /// Web console administrators, kept apart from SFTP accounts.
    pub fn admins_file(&self) -> PathBuf {
        self.0.join("admins.toml")
    }
    /// Shared folders mounted into users' trees.
    pub fn shares_file(&self) -> PathBuf {
        self.0.join("shares.toml")
    }
    /// Enrolled agents (§18.3).
    pub fn agents_file(&self) -> PathBuf {
        self.0.join("agents.toml")
    }
    /// Last known quota usage, read until the startup scan finishes.
    pub fn usage_file(&self) -> PathBuf {
        self.0.join("usage.toml")
    }
    pub fn log_dir(&self) -> PathBuf {
        self.0.join("logs")
    }
    pub fn audit_dir(&self) -> PathBuf {
        self.0.join("audit")
    }
}

impl Config {
    /// Loads the config, writing the defaults first if the file does not exist.
    /// Reads config.toml without creating it: defaults when there is none.
    pub fn load(dir: &DataDir) -> anyhow::Result<Self> {
        let path = dir.config_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn load_or_init(dir: &DataDir) -> anyhow::Result<Self> {
        let path = dir.config_file();
        if !path.exists() {
            let cfg = Config::default();
            cfg.save(dir)?;
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, dir: &DataDir) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self)?;
        write_atomic(&dir.config_file(), text.as_bytes())?;
        Ok(())
    }
}
