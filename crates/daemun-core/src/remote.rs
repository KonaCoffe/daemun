//! Options of remote shares (docs/DESIGN.md §16.6, §16.7). Each kind is one struct with a
//! default for every option; `shares.toml` keeps only what differs from the default, and a
//! key the struct does not know, or one that is designed but not built yet, is refused when
//! the share is read or saved.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::dur::Dur;
use crate::secret::Secret;

/// Checks that go beyond types: required fields and combinations.
pub trait Options: Serialize + DeserializeOwned + Default + Clone + PartialEq {
    /// Keys that the design has but this build does not do yet.
    const NOT_YET: &'static [&'static str];
    /// Keys always written, even when equal to the default.
    const ALWAYS: &'static [&'static str];
    fn check(&self) -> Result<(), String>;
}

/// `T` as stored: only non-default keys are written, and reading refuses unknown keys.
#[derive(Clone, PartialEq)]
pub struct Opts<T>(pub T);

impl<T> Deref for Opts<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Opts<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: fmt::Debug> fmt::Debug for Opts<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: Options> Opts<T> {
    /// The options as a table, defaults left out.
    pub fn to_table(&self) -> Result<toml::Table, String> {
        let full = toml::Table::try_from(&self.0).map_err(|e| e.to_string())?;
        let defaults = toml::Table::try_from(T::default()).map_err(|e| e.to_string())?;
        Ok(full
            .into_iter()
            .filter(|(k, v)| T::ALWAYS.contains(&k.as_str()) || defaults.get(k) != Some(v))
            .collect())
    }

    pub fn from_table(table: toml::Table) -> Result<Self, String> {
        if let Some(k) = table.keys().find(|k| T::NOT_YET.contains(&k.as_str())) {
            return Err(format!("option '{k}' is not supported yet"));
        }
        let v: T = toml::Value::Table(table)
            .try_into()
            .map_err(|e: toml::de::Error| e.message().to_string())?;
        v.check()?;
        Ok(Opts(v))
    }

    /// Applies `key = value` changes. An empty string puts an option back to its default
    /// (for a password: removes it).
    pub fn with(&self, changes: &toml::Table) -> Result<Self, String> {
        let mut table = self.to_table()?;
        for (k, v) in changes {
            if v.as_str() == Some("") {
                table.remove(k);
            } else {
                table.insert(k.clone(), v.clone());
            }
        }
        Self::from_table(table)
    }
}

impl<T: Options> Serialize for Opts<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_table()
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }
}

impl<'de, T: Options> Deserialize<'de> for Opts<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let table = toml::Table::deserialize(d)?;
        Self::from_table(table).map_err(serde::de::Error::custom)
    }
}

/// Reads `value` the way TOML would (`4`, `true`, `"x"`, `[...]`), else as a plain string.
/// For `--opt key=value` on the command line.
pub fn parse_opt(arg: &str) -> Result<(String, toml::Value), String> {
    let (k, v) = arg
        .split_once('=')
        .ok_or_else(|| format!("'{arg}' is not key=value"))?;
    let k = k.trim().to_string();
    let v = v.trim();
    let value = toml::from_str::<toml::Table>(&format!("v = {v}"))
        .ok()
        .and_then(|mut t| t.remove("v"))
        .unwrap_or_else(|| toml::Value::String(v.to_string()));
    Ok((k, value))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FtpTls {
    /// `AUTH TLS` on the normal port.
    #[default]
    Explicit,
    /// `AUTH TLS`, or plain FTP from a server that does not offer it. Someone in between can
    /// take the offer away and read the password, so this is never the default.
    ExplicitIfAvailable,
    /// TLS from the first byte, usually port 990.
    Implicit,
    /// Plain FTP.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TlsMin {
    #[default]
    #[serde(rename = "1.2")]
    V12,
    #[serde(rename = "1.3")]
    V13,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataProtection {
    /// `PROT P`: data connections encrypted too.
    #[default]
    Private,
    /// `PROT C`: only the control connection is encrypted.
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoOnOff {
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FtpMode {
    #[default]
    Passive,
    Active,
}

/// What happens after a remote share stops answering (§20.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reconnect {
    /// Try again by itself, waiting longer each time (`retry_delay` up to `retry_max`).
    #[default]
    Auto,
    /// Stay off until an admin reconnects it.
    Manual,
}

/// The settings that decide how a remote share's state is watched and restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthOpts {
    pub reconnect: Reconnect,
    /// First wait after a failure; doubled each time.
    pub retry_delay: Dur,
    pub retry_max: Dur,
    /// How often an open, unused connection is checked; zero turns checks off.
    pub health_interval: Dur,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassiveCmd {
    /// `EPSV`, falling back to `PASV`.
    #[default]
    Auto,
    Epsv,
    Pasv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassiveHost {
    /// Connect to the control connection's address whatever `PASV` says (NAT, FTP bounce).
    #[default]
    Control,
    /// Use the address in the `PASV` reply.
    Reply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferType {
    #[default]
    Binary,
    Ascii,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ListCmd {
    /// `MLSD` when `FEAT` lists it, else `LIST`.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "mlsd")]
    Mlsd,
    #[serde(rename = "list")]
    List,
    #[serde(rename = "list -a")]
    ListAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListFormat {
    #[default]
    Auto,
    Unix,
    Dos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Upload {
    /// Writes go straight to `STOR` in offset order.
    #[default]
    Stream,
    /// Written to a local file first, sent at close.
    Spool,
}

/// A remote FTP or FTPS server (§16.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FtpShare {
    pub host: String,
    /// 21, or 990 for implicit TLS.
    pub port: Option<u16>,
    pub tls: FtpTls,
    pub tls_min: TlsMin,
    /// CA file (PEM) for a server whose certificate the system does not trust.
    pub ca: Option<PathBuf>,
    /// SHA-256 of the server certificate, `AB:CD:...`, instead of a CA.
    pub pin_sha256: Option<String>,
    /// Replaces the pin by itself whenever the server's certificate changes.
    pub pin_renew: bool,
    /// Name to check in the certificate when `host` is an address.
    pub server_name: Option<String>,
    pub data_protection: DataProtection,
    pub user: String,
    pub password: Option<Secret>,
    pub account: Option<String>,
    pub init_commands: Vec<String>,
    pub root: String,
    pub encoding: String,
    pub utf8_opts: AutoOnOff,
    pub connect_timeout: Dur,
    pub command_timeout: Dur,
    pub data_timeout: Dur,
    pub retries: u32,
    pub retry_delay: Dur,
    pub reconnect: Reconnect,
    pub retry_max: Dur,
    pub health_interval: Dur,
    pub max_connections: u32,
    pub idle_timeout: Dur,
    pub keepalive: Dur,
    pub mode: FtpMode,
    pub passive_cmd: PassiveCmd,
    pub passive_host: PassiveHost,
    pub transfer_type: TransferType,
    pub list_cmd: ListCmd,
    pub list_format: ListFormat,
    pub show_hidden: bool,
    /// Time zone of `LIST` times: `UTC` or a fixed offset such as `+09:00`.
    pub server_timezone: String,
    pub list_cache: Dur,
    pub upload: Upload,
    pub resume: bool,
    pub preserve_mtime: bool,
}

impl Default for FtpShare {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: None,
            tls: FtpTls::Explicit,
            tls_min: TlsMin::V12,
            ca: None,
            pin_sha256: None,
            pin_renew: false,
            server_name: None,
            data_protection: DataProtection::Private,
            user: "anonymous".into(),
            password: None,
            account: None,
            init_commands: Vec::new(),
            root: "/".into(),
            encoding: "utf-8".into(),
            utf8_opts: AutoOnOff::Auto,
            connect_timeout: Dur::secs(15),
            command_timeout: Dur::secs(30),
            data_timeout: Dur::secs(60),
            retries: 2,
            retry_delay: Dur::secs(2),
            reconnect: Reconnect::Auto,
            retry_max: Dur::secs(300),
            health_interval: Dur::secs(60),
            max_connections: 4,
            idle_timeout: Dur::secs(60),
            keepalive: Dur::secs(30),
            mode: FtpMode::Passive,
            passive_cmd: PassiveCmd::Auto,
            passive_host: PassiveHost::Control,
            transfer_type: TransferType::Binary,
            list_cmd: ListCmd::Auto,
            list_format: ListFormat::Auto,
            show_hidden: false,
            server_timezone: "UTC".into(),
            list_cache: Dur::secs(5),
            upload: Upload::Stream,
            resume: true,
            preserve_mtime: true,
        }
    }
}

impl FtpShare {
    pub fn health_opts(&self) -> HealthOpts {
        HealthOpts {
            reconnect: self.reconnect,
            retry_delay: self.retry_delay,
            retry_max: self.retry_max,
            health_interval: self.health_interval,
        }
    }

    pub fn port(&self) -> u16 {
        self.port.unwrap_or(match self.tls {
            FtpTls::Implicit => 990,
            _ => 21,
        })
    }

    /// Minutes east of UTC for `LIST` times.
    pub fn tz_offset_minutes(&self) -> Result<i32, String> {
        parse_offset(&self.server_timezone)
    }
}

fn parse_offset(tz: &str) -> Result<i32, String> {
    let t = tz.trim();
    if t.eq_ignore_ascii_case("utc") || t == "Z" {
        return Ok(0);
    }
    let bad = || format!("server_timezone '{tz}' must be UTC or an offset such as +09:00");
    let (sign, rest) = match t.as_bytes().first() {
        Some(b'+') => (1, &t[1..]),
        Some(b'-') => (-1, &t[1..]),
        _ => return Err(bad()),
    };
    let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
    let (h, m): (i32, i32) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    if h > 14 || m > 59 {
        return Err(bad());
    }
    Ok(sign * (h * 60 + m))
}

/// A folder an agent exports (§19): reached through the agent's tunnel, so there is no
/// address, host key or password to set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentShare {
    pub agent: String,
    pub export: String,
    /// Folder inside the export shown at the mount point.
    pub root: String,
    pub connect_timeout: Dur,
    pub retries: u32,
    pub retry_delay: Dur,
    pub reconnect: Reconnect,
    pub retry_max: Dur,
    pub health_interval: Dur,
    pub max_connections: u32,
    pub preserve_mtime: bool,
}

impl Default for AgentShare {
    fn default() -> Self {
        Self {
            agent: String::new(),
            export: String::new(),
            root: "/".into(),
            connect_timeout: Dur::secs(15),
            retries: 1,
            retry_delay: Dur::secs(2),
            reconnect: Reconnect::Auto,
            retry_max: Dur::secs(300),
            health_interval: Dur::secs(60),
            max_connections: 1,
            preserve_mtime: true,
        }
    }
}

impl AgentShare {
    pub fn health_opts(&self) -> HealthOpts {
        HealthOpts {
            reconnect: self.reconnect,
            retry_delay: self.retry_delay,
            retry_max: self.retry_max,
            health_interval: self.health_interval,
        }
    }

    /// The path on the agent: the export, then `root` inside it.
    pub fn base(&self) -> String {
        let root = self.root.trim_matches('/');
        if root.is_empty() {
            format!("/{}", self.export)
        } else {
            format!("/{}/{root}", self.export)
        }
    }

    /// The same settings as an SFTP share, for the relay's connection pool. Address and
    /// account mean nothing here: the pool reaches the agent through its tunnel.
    pub fn as_sftp(&self) -> SftpShare {
        SftpShare {
            host: self.agent.clone(),
            user: crate::agents::SERVICE_IDENTITY.into(),
            connect_timeout: self.connect_timeout,
            retries: self.retries,
            retry_delay: self.retry_delay,
            reconnect: self.reconnect,
            retry_max: self.retry_max,
            health_interval: self.health_interval,
            keepalive: Dur::secs(0),
            max_connections: self.max_connections,
            preserve_mtime: self.preserve_mtime,
            rename: RenameMode::Auto,
            root: self.base(),
            ..SftpShare::default()
        }
    }
}

impl Options for AgentShare {
    const NOT_YET: &'static [&'static str] = &[];
    const ALWAYS: &'static [&'static str] = &["agent", "export"];

    fn check(&self) -> Result<(), String> {
        crate::agents::validate_name(&self.agent).map_err(|e| e.to_string())?;
        crate::agents::validate_export_name(&self.export).map_err(|e| e.to_string())?;
        if !self.root.starts_with('/') {
            return Err(format!("root '{}' must start with /", self.root));
        }
        if self.root.split('/').any(|c| c == ".." || c == ".") {
            return Err(format!("root '{}' may not hold . or ..", self.root));
        }
        if self.max_connections == 0 {
            return Err("max_connections must be at least 1".into());
        }
        Ok(())
    }
}

fn check_common(host: &str, root: &str, encoding: &str) -> Result<(), String> {
    if host.trim().is_empty() {
        return Err("host is required".into());
    }
    if host.contains(['/', ' ', '@']) {
        return Err(format!("host '{host}' should be a name or an address only"));
    }
    if !root.starts_with('/') {
        return Err(format!("root '{root}' must start with /"));
    }
    if encoding_rs_label_ok(encoding) {
        Ok(())
    } else {
        Err(format!("unknown encoding '{encoding}'"))
    }
}

/// The encodings the relay converts names with. Kept as a list here so the core crate does not
/// need encoding_rs; the server maps each label.
pub const ENCODINGS: &[&str] = &[
    "utf-8",
    "cp949",
    "euc-kr",
    "windows-949",
    "shift_jis",
    "euc-jp",
    "gb18030",
    "gbk",
    "big5",
    "windows-1252",
    "iso-8859-1",
];

fn encoding_rs_label_ok(label: &str) -> bool {
    ENCODINGS.iter().any(|e| e.eq_ignore_ascii_case(label))
}

impl Options for FtpShare {
    const NOT_YET: &'static [&'static str] = &[
        "source_addr",
        "active_addr",
        "active_ports",
        "tls_session_reuse",
        "ccc",
        "client_cert",
        "client_key",
        "temp_upload",
        "temp_suffix",
        "rate_limit",
    ];
    const ALWAYS: &'static [&'static str] = &["host"];

    fn check(&self) -> Result<(), String> {
        check_common(&self.host, &self.root, &self.encoding)?;
        if self.mode == FtpMode::Active {
            return Err("option 'mode = active' is not supported yet; use passive".into());
        }
        if self.data_protection == DataProtection::Clear {
            return Err("option 'data_protection = clear' is not supported: the data connection is always protected when the control connection is".into());
        }
        if self.upload == Upload::Spool {
            return Err("option 'upload = spool' is not supported yet; use stream".into());
        }
        if self.max_connections == 0 {
            return Err("max_connections must be at least 1".into());
        }
        if self.tls == FtpTls::None
            && (self.ca.is_some()
                || self.pin_sha256.is_some()
                || self.pin_renew
                || self.server_name.is_some())
        {
            return Err(
                "ca, pin_sha256, pin_renew and server_name mean nothing with tls = none".into(),
            );
        }
        if let Some(pin) = &self.pin_sha256 {
            parse_pin(pin)?;
        }
        if self.ca.is_some() && self.pin_sha256.is_some() {
            return Err("give either ca or pin_sha256, not both".into());
        }
        self.tz_offset_minutes()?;
        Ok(())
    }
}

/// `AB:CD:...` (or plain hex) as 32 bytes.
pub fn parse_pin(pin: &str) -> Result<[u8; 32], String> {
    let hex: String = pin.chars().filter(|c| *c != ':').collect();
    let bad = || format!("pin_sha256 '{pin}' must be 32 bytes of hex, such as AB:CD:...");
    // Checked before slicing: a multibyte character would split, and `from_str_radix`
    // alone would take a `+` sign.
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| bad())?;
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SftpAuth {
    #[default]
    #[serde(rename = "password")]
    Password,
    #[serde(rename = "key")]
    Key,
    #[serde(rename = "key+password")]
    KeyAndPassword,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenameMode {
    /// `posix-rename@openssh.com` when offered, else plain rename.
    #[default]
    Auto,
    Posix,
    Plain,
}

/// A remote SFTP server (§16.7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SftpShare {
    pub host: String,
    pub port: u16,
    /// `SHA256:...` of the server's host key. Nothing connects until it is set.
    pub host_key: Option<String>,
    pub auth: SftpAuth,
    pub user: String,
    pub password: Option<Secret>,
    /// OpenSSH private key text.
    pub key: Option<Secret>,
    pub key_passphrase: Option<Secret>,
    pub connect_timeout: Dur,
    pub retries: u32,
    pub retry_delay: Dur,
    pub reconnect: Reconnect,
    pub retry_max: Dur,
    pub health_interval: Dur,
    pub keepalive: Dur,
    pub max_connections: u32,
    pub max_channels: u32,
    pub legacy_algorithms: bool,
    pub encoding: String,
    pub preserve_mtime: bool,
    pub rename: RenameMode,
    pub root: String,
}

impl Default for SftpShare {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 22,
            host_key: None,
            auth: SftpAuth::Password,
            user: String::new(),
            password: None,
            key: None,
            key_passphrase: None,
            connect_timeout: Dur::secs(15),
            retries: 2,
            retry_delay: Dur::secs(2),
            reconnect: Reconnect::Auto,
            retry_max: Dur::secs(300),
            health_interval: Dur::secs(60),
            keepalive: Dur::secs(30),
            max_connections: 1,
            max_channels: 8,
            legacy_algorithms: false,
            encoding: "utf-8".into(),
            preserve_mtime: true,
            rename: RenameMode::Auto,
            root: "/".into(),
        }
    }
}

impl SftpShare {
    pub fn health_opts(&self) -> HealthOpts {
        HealthOpts {
            reconnect: self.reconnect,
            retry_delay: self.retry_delay,
            retry_max: self.retry_max,
            health_interval: self.health_interval,
        }
    }
}

impl Options for SftpShare {
    const NOT_YET: &'static [&'static str] = &[
        "source_addr",
        "kex",
        "ciphers",
        "macs",
        "host_key_algorithms",
        "legacy_algorithms",
        "max_channels",
        "temp_upload",
        "rate_limit",
    ];
    const ALWAYS: &'static [&'static str] = &["host", "user"];

    fn check(&self) -> Result<(), String> {
        check_common(&self.host, &self.root, &self.encoding)?;
        if self.user.is_empty() {
            return Err("user is required".into());
        }
        if !self.encoding.eq_ignore_ascii_case("utf-8") {
            return Err("only encoding = utf-8 is supported for SFTP yet".into());
        }
        if self.max_connections == 0 || self.max_channels == 0 {
            return Err("max_connections and max_channels must be at least 1".into());
        }
        if let Some(k) = &self.host_key
            && !k.starts_with("SHA256:")
        {
            return Err(format!("host_key '{k}' must look like SHA256:..."));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changes_are_written_and_unknown_keys_refused() {
        let opts = Opts(FtpShare {
            host: "10.0.5.20".into(),
            encoding: "cp949".into(),
            ..Default::default()
        });
        let table = opts.to_table().unwrap();
        assert_eq!(table.len(), 2, "{table:?}");
        assert_eq!(Opts::<FtpShare>::from_table(table).unwrap(), opts);

        let mut t = toml::Table::new();
        t.insert("host".into(), "h".into());
        t.insert("ccc".into(), true.into());
        assert!(
            Opts::<FtpShare>::from_table(t.clone())
                .unwrap_err()
                .contains("not supported yet")
        );
        t.remove("ccc");
        t.insert("colour".into(), "red".into());
        assert!(
            Opts::<FtpShare>::from_table(t)
                .unwrap_err()
                .contains("colour")
        );
    }

    #[test]
    fn changes_apply_and_empty_resets() {
        let opts = Opts(FtpShare {
            host: "h".into(),
            retries: 5,
            ..Default::default()
        });
        let (k, v) = parse_opt("retries = ")
            .map(|(k, _)| (k, toml::Value::from("")))
            .unwrap();
        let mut ch = toml::Table::new();
        ch.insert(k, v);
        let (k, v) = parse_opt("passive_host=reply").unwrap();
        ch.insert(k, v);
        let (k, v) = parse_opt("max_connections=2").unwrap();
        ch.insert(k, v);
        let next = opts.with(&ch).unwrap();
        assert_eq!(next.retries, 2);
        assert_eq!(next.passive_host, PassiveHost::Reply);
        assert_eq!(next.max_connections, 2);
        let mut bad = toml::Table::new();
        bad.insert("mode".into(), "active".into());
        assert!(opts.with(&bad).is_err());
    }

    #[test]
    fn offsets_and_pins() {
        assert_eq!(parse_offset("+09:00"), Ok(540));
        assert_eq!(parse_offset("-03:30"), Ok(-210));
        assert!(parse_offset("Asia/Seoul").is_err());
        let pin = format!("{}CD", "AB:".repeat(31));
        assert_eq!(parse_pin(&pin).unwrap()[31], 0xCD);
        assert!(parse_pin("AB:CD").is_err());
        // 64 bytes, but with multibyte characters or a sign: refused, not a panic.
        assert!(parse_pin(&format!("{}가가", "AB".repeat(29))).is_err());
        assert!(parse_pin(&format!("+F{}", "AB".repeat(31))).is_err());
    }
}
