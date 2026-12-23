use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;
use crate::reason::Reason;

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
    /// Who may connect: `any`, or addresses and ranges, comma-separated. Private networks
    /// unless changed (§10).
    pub remote: String,
}

/// The private networks: RFC 1918, and their IPv6 counterparts with link-local.
pub const PRIVATE_NETWORKS: &str = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7,fe80::/10";

/// Whether `remote` lets every address in.
pub fn remote_is_any(remote: &str) -> bool {
    remote
        .split(',')
        .any(|a| matches!(a.trim(), "*") || a.trim().eq_ignore_ascii_case("any"))
}

/// The first and last address of one entry of `[firewall].remote`: an address, a prefix
/// (`10.0.0.0/8`) or a range (`10.0.0.5-10.0.0.9`).
pub(crate) fn remote_range(entry: &str) -> Option<(IpAddr, IpAddr)> {
    if let Some((from, to)) = entry.split_once('-') {
        let (from, to): (IpAddr, IpAddr) = (from.trim().parse().ok()?, to.trim().parse().ok()?);
        return (from.is_ipv4() == to.is_ipv4() && from <= to).then_some((from, to));
    }
    let Some((addr, len)) = entry.split_once('/') else {
        let ip = entry.parse().ok()?;
        return Some((ip, ip));
    };
    let len: u32 = len.parse().ok()?;
    match addr.parse().ok()? {
        IpAddr::V4(a) if (1..=32).contains(&len) => {
            let host = u32::MAX.checked_shr(len).unwrap_or(0);
            let net = u32::from(a) & !host;
            Some((IpAddr::V4(net.into()), IpAddr::V4((net | host).into())))
        }
        IpAddr::V6(a) if (1..=128).contains(&len) => {
            let host = u128::MAX.checked_shr(len).unwrap_or(0);
            let net = u128::from(a) & !host;
            Some((IpAddr::V6(net.into()), IpAddr::V6((net | host).into())))
        }
        _ => None,
    }
}

/// `[firewall].remote` as typed, checked and without spaces. Windows' own `LocalSubnet` is
/// accepted too.
pub fn check_remote(text: &str) -> Result<String, Reason> {
    let bad = |value: &str| Reason::FirewallRemote {
        value: value.into(),
    };
    if remote_is_any(text) {
        return if text.trim().contains(',') {
            Err(bad(text))
        } else {
            Ok("any".into())
        };
    }
    let mut out = Vec::new();
    for entry in text.split(',').map(str::trim) {
        if entry.eq_ignore_ascii_case("localsubnet") {
            out.push("LocalSubnet");
        } else if remote_range(entry).is_some() {
            out.push(entry);
        } else {
            return Err(bad(entry));
        }
    }
    Ok(out.join(","))
}

/// Whether the rule lets `ip` in. `None` when that depends on this computer's networks
/// (`LocalSubnet`). Loopback never passes the firewall.
pub fn remote_allows(remote: &str, ip: IpAddr) -> Option<bool> {
    let ip = ip.to_canonical();
    if ip.is_loopback() || remote_is_any(remote) {
        return Some(true);
    }
    let mut unsure = false;
    for entry in remote.split(',').map(str::trim) {
        if entry.eq_ignore_ascii_case("localsubnet") {
            unsure = true;
        } else if let Some((from, to)) = remote_range(entry)
            && from.is_ipv4() == ip.is_ipv4()
            && (from..=to).contains(&ip)
        {
            return Some(true);
        }
    }
    (!unsure).then_some(false)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub enabled: bool,
    /// Loopback by default. Any other address requires `tls_cert` and `tls_key`, or
    /// `allow_http`.
    pub listen: String,
    /// Serve plain HTTP beyond loopback when there is no certificate. Passwords and session
    /// cookies then cross the network unencrypted.
    pub allow_http: bool,
    pub tls_cert: Option<std::path::PathBuf>,
    pub tls_key: Option<std::path::PathBuf>,
    pub session_ttl_secs: u64,
    /// The web terminal (§24): a shell as the service account, in the browser. Off unless
    /// turned on, and then only for administrators with the terminal right.
    pub terminal: bool,
}

impl Default for FirewallConfig {
    fn default() -> Self {
        Self {
            manage: true,
            rule_name: "Daemun SSH".into(),
            remote: PRIVATE_NETWORKS.into(),
        }
    }
}

impl WebConfig {
    /// `https` with a certificate, else `http`.
    pub fn scheme(&self) -> &'static str {
        if self.tls_cert.is_some() {
            "https"
        } else {
            "http"
        }
    }
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: "127.0.0.1:8022".into(),
            allow_http: false,
            tls_cert: None,
            tls_key: None,
            session_ttl_secs: 8 * 3600,
            terminal: false,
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
    /// The code for the first administrator, while there is none (`setup.rs`).
    pub fn setup_file(&self) -> PathBuf {
        self.0.join("admin-setup.toml")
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

    /// Puts what an installer asked for into this config and checks the result.
    pub fn apply_install(&mut self, s: &InstallSettings) -> anyhow::Result<()> {
        if let Some(port) = s.port {
            self.server.port = port;
        }
        match s.web.as_deref() {
            None => {}
            Some(WEB_OFF) => self.web.enabled = false,
            Some(listen) => {
                self.web.enabled = true;
                self.web.listen = check_web_listen(listen)?.to_string();
            }
        }
        if let Some(cert) = &s.tls_cert {
            self.web.tls_cert = Some(cert.clone());
        }
        if let Some(key) = &s.tls_key {
            self.web.tls_key = Some(key.clone());
        }
        if let Some(remote) = &s.remote {
            self.firewall.remote = check_remote(remote)?;
        }
        self.check_install()
    }

    /// What the installers check before they write a config: the web console can start
    /// with it and does not take the SFTP port.
    pub fn check_install(&self) -> anyhow::Result<()> {
        if self.server.port == 0 {
            bail!("the SFTP port must be 1-65535");
        }
        if !self.web.enabled {
            return Ok(());
        }
        let web = check_web_listen(&self.web.listen)?;
        if web.port() == self.server.port {
            bail!(
                "the web console and SFTP cannot share port {}",
                self.server.port
            );
        }
        match (&self.web.tls_cert, &self.web.tls_key) {
            (Some(_), Some(_)) | (None, None) => {}
            _ => bail!("the web console needs both a TLS certificate and its key, or neither"),
        }
        if !web.ip().is_loopback() && self.web.tls_cert.is_none() && !self.web.allow_http {
            bail!(
                "the web console on {web} is reachable from other computers and needs TLS: \
                 give a certificate and key (PEM), listen on 127.0.0.1, or accept plain \
                 HTTP with [web].allow_http = true"
            );
        }
        Ok(())
    }
}

/// `web` value that turns the web console off.
pub const WEB_OFF: &str = "off";

/// What the installers (setup.exe, the MSI, docs/DESIGN.md §14.3) set in config.toml.
/// `None` leaves the value as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallSettings {
    /// SFTP port.
    pub port: Option<u16>,
    /// The web console's `address:port`, or [`WEB_OFF`].
    pub web: Option<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    /// `[firewall].remote`.
    pub remote: Option<String>,
}

/// A port typed into an installer: 1-65535.
pub fn check_port(text: &str) -> anyhow::Result<u16> {
    match text.trim().parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => bail!(
            "{:?} is not a port: give a number from 1 to 65535",
            text.trim()
        ),
    }
}

/// The web console's listen address: an IP address and a port (`127.0.0.1:8022`,
/// `[::1]:8022`). Host names are not accepted, since the server binds to it.
pub fn check_web_listen(text: &str) -> anyhow::Result<std::net::SocketAddr> {
    let addr: std::net::SocketAddr = text.trim().parse().map_err(|_| {
        anyhow::anyhow!(
            "{:?} is not an address and port such as 127.0.0.1:8022",
            text.trim()
        )
    })?;
    if addr.port() == 0 {
        bail!("the web console port must be 1-65535");
    }
    Ok(addr)
}

#[cfg(test)]
mod install_tests {
    use super::*;

    #[test]
    fn ports_are_one_to_65535() {
        assert_eq!(check_port(" 2222 ").unwrap(), 2222);
        assert!(check_port("0").is_err());
        assert!(check_port("65536").is_err());
        assert!(check_port("ssh").is_err());
    }

    #[test]
    fn installer_settings_change_only_what_they_name() {
        let mut cfg = Config::default();
        cfg.apply_install(&InstallSettings::default()).unwrap();
        assert_eq!(cfg.server.port, 2222);
        assert_eq!(cfg.web.listen, "127.0.0.1:8022");

        let s = InstallSettings {
            port: Some(22),
            web: Some("127.0.0.1:9000".into()),
            ..Default::default()
        };
        cfg.apply_install(&s).unwrap();
        assert_eq!(
            (cfg.server.port, cfg.web.listen.as_str()),
            (22, "127.0.0.1:9000")
        );

        let off = InstallSettings {
            web: Some(WEB_OFF.into()),
            ..Default::default()
        };
        cfg.apply_install(&off).unwrap();
        assert!(!cfg.web.enabled);
    }

    #[test]
    fn only_private_networks_may_connect_unless_changed() {
        let remote = FirewallConfig::default().remote;
        assert_eq!(check_remote(&remote).unwrap(), remote);
        let allows = |ip: &str| remote_allows(&remote, ip.parse().unwrap());
        for ip in [
            "10.1.2.3",
            "172.31.0.1",
            "192.168.0.9",
            "fd00::1",
            "::ffff:10.0.0.1",
            "127.0.0.1",
        ] {
            assert_eq!(allows(ip), Some(true), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "2001:db8::1"] {
            assert_eq!(allows(ip), Some(false), "{ip}");
        }
        // Old files keep what they say; the web terminal is off in them too.
        let old: Config = toml::from_str("[firewall]\nremote = \"any\"\n[web]\n").unwrap();
        assert!(remote_is_any(&old.firewall.remote) && !old.web.terminal);
    }

    #[test]
    fn firewall_addresses_are_checked() {
        assert_eq!(check_remote(" ANY ").unwrap(), "any");
        assert_eq!(check_remote("*").unwrap(), "any");
        assert_eq!(
            check_remote("10.0.0.5, 10.0.1.1-10.0.1.9 ,localsubnet").unwrap(),
            "10.0.0.5,10.0.1.1-10.0.1.9,LocalSubnet"
        );
        for bad in [
            "",
            "10.0.0.0/33",
            "0.0.0.0/0",
            "10.0.0.9-10.0.0.1",
            "office",
            "10.0.0.1,any",
            "10.0.0.1,",
        ] {
            assert!(check_remote(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            remote_allows("LocalSubnet", "8.8.8.8".parse().unwrap()),
            None
        );
        assert_eq!(
            remote_allows("10.0.1.1-10.0.1.9", "10.0.1.5".parse().unwrap()),
            Some(true)
        );
    }

    #[test]
    fn a_console_beyond_loopback_needs_tls() {
        let mut cfg = Config::default();
        let open = InstallSettings {
            web: Some("0.0.0.0:8022".into()),
            ..Default::default()
        };
        assert!(cfg.clone().apply_install(&open).is_err());
        // Plain HTTP only when the administrator asked for it; half a TLS pair never passes.
        let mut http = cfg.clone();
        http.web.allow_http = true;
        http.apply_install(&open).unwrap();
        http.web.tls_cert = Some("web.crt".into());
        assert!(http.check_install().is_err());
        let tls = InstallSettings {
            tls_cert: Some("web.crt".into()),
            tls_key: Some("web.key".into()),
            ..open
        };
        cfg.apply_install(&tls).unwrap();
        assert_eq!(cfg.web.listen, "0.0.0.0:8022");
    }

    #[test]
    fn sftp_and_console_do_not_share_a_port() {
        let s = InstallSettings {
            port: Some(8022),
            ..Default::default()
        };
        assert!(Config::default().apply_install(&s).is_err());
    }
}
