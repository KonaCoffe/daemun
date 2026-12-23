//! Types the admin surfaces share: the control pipe (CLI), the web API and the SPA.
//! Field names are the JSON contract; change them only together with `web/src/api.ts`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::perm::Perm;
use crate::reason::{Kind, Reason};
use crate::shares::ShareKind;
use crate::size::ByteSize;
use crate::sshkey::SshKey;
use crate::users::Mount;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    pub listen_addr: String,
    pub port: u16,
    /// False while the gate is closed: no new connections, running sessions continue.
    pub gate_open: bool,
    pub sessions: usize,
    pub uptime_secs: u64,
    pub host_key_fingerprint: String,
    pub firewall: FirewallState,
    /// Who the rule lets in: `[firewall].remote`.
    #[serde(default)]
    pub firewall_remote: String,
    pub run_mode: RunMode,
    /// The last self-update (§22), if there was one.
    #[serde(default)]
    pub last_update: Option<crate::update::UpdateSummary>,
    /// What the server runs on, so the console can word its hints (§25). Servers before
    /// this field ran on Windows only.
    #[serde(default)]
    pub platform: Platform,
    /// Running inside a container (Docker, Podman), where the image is updated instead.
    #[serde(default)]
    pub container: bool,
    /// The data folder this server uses (config, accounts, keys).
    #[serde(default)]
    pub data_dir: String,
}

/// The two kinds of files kept by day in the data folder (§7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    /// `audit/`: who did what. Its own pruning is audited.
    Audit,
    /// `logs/`: everything the server said.
    Server,
}

/// Files of one kind on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogUsage {
    pub files: usize,
    pub bytes: u64,
    /// The oldest day kept, `YYYY-MM-DD` (UTC).
    pub oldest: Option<String>,
    /// Days kept by the cleanup, 0 for ever.
    pub keep_days: u32,
    /// MB kept in all by the cleanup, 0 for no limit.
    #[serde(default)]
    pub max_mb: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogStorage {
    pub audit: LogUsage,
    pub server: LogUsage,
}

/// What a cleanup removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneResult {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    #[default]
    Windows,
    Linux,
    Macos,
    /// Another Unix system.
    Unix,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "linux") {
            Platform::Linux
        } else if cfg!(target_os = "macos") {
            Platform::Macos
        } else {
            Platform::Unix
        }
    }
}

/// True inside a Docker or Podman container (they leave these marker files).
pub fn in_container() -> bool {
    !cfg!(windows)
        && (std::path::Path::new("/.dockerenv").exists()
            || std::path::Path::new("/run/.containerenv").exists())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    Foreground,
    Service,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FirewallState {
    /// `[firewall].manage = false`, or not on Windows.
    Unmanaged,
    InSync {
        rule: String,
    },
    OutOfSync {
        reason: String,
    },
    /// Group policy ignores local rules, so ours has no effect.
    OverriddenByPolicy,
    /// The process may not change firewall rules (virtual account); run `daemun firewall sync` as admin.
    NoPermission,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInfo {
    pub name: String,
    pub home: PathBuf,
    pub perm: Perm,
    pub enabled: bool,
    /// May open a shell or run commands over SSH (as the service's account).
    #[serde(default)]
    pub shell: bool,
    /// Limit for the home, if any.
    #[serde(default)]
    pub quota: Option<ByteSize>,
    /// Bytes used in the home; known only when it has a limit.
    #[serde(default)]
    pub used: Option<u64>,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    /// Agents the account may reach with `ssh -J` (names or `*` patterns).
    #[serde(default)]
    pub agents: Vec<String>,
    /// Public keys the account may log in with.
    #[serde(default)]
    pub keys: Vec<SshKeyInfo>,
    /// Only a key logs in, the password does not.
    #[serde(default)]
    pub key_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshKeyInfo {
    /// The `authorized_keys` line.
    pub line: String,
    pub fingerprint: String,
}

impl SshKeyInfo {
    pub fn list(lines: &[String]) -> Vec<Self> {
        lines
            .iter()
            .map(|line| Self {
                line: line.clone(),
                // Checked when saved; a line broken by hand shows without one.
                fingerprint: SshKey::parse(line)
                    .map(|k| k.fingerprint())
                    .unwrap_or_default(),
            })
            .collect()
    }
}

/// A web console administrator, without the password hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminInfo {
    pub name: String,
    /// The server administrator right (§12.4).
    pub server: bool,
    /// The web terminal right; works only while `[web].terminal` is on.
    pub terminal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewAdmin {
    pub name: String,
    pub password: String,
    #[serde(default)]
    pub server: bool,
    #[serde(default)]
    pub terminal: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminPatch {
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub server: Option<bool>,
    #[serde(default)]
    pub terminal: Option<bool>,
}

/// A change of `[firewall]`; what is left out stays.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FirewallPatch {
    /// `false` also removes Daemun's rule.
    #[serde(default)]
    pub manage: Option<bool>,
    #[serde(default)]
    pub remote: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewUser {
    pub name: String,
    pub password: String,
    pub home: PathBuf,
    pub perm: Perm,
    #[serde(default)]
    pub shell: bool,
    #[serde(default)]
    pub quota: Option<ByteSize>,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub agents: Vec<String>,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub key_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserPatch {
    pub password: Option<String>,
    pub home: Option<PathBuf>,
    pub perm: Option<Perm>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub shell: Option<bool>,
    /// New home limit; `0` removes it.
    #[serde(default)]
    pub quota: Option<ByteSize>,
    /// Agents for `ssh -J`; an empty list takes them all away.
    #[serde(default)]
    pub agents: Option<Vec<String>>,
    /// Replaces the public keys.
    #[serde(default)]
    pub keys: Option<Vec<String>>,
    #[serde(default)]
    pub key_only: Option<bool>,
}

/// A shared folder as the console shows it. Never carries secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareInfo {
    pub name: String,
    #[serde(flatten)]
    pub kind: ShareKind,
    pub quota: Option<ByteSize>,
    /// Bytes used; known only when the share has a limit.
    pub used: Option<u64>,
    pub allow_symlink_create: bool,
    /// Accounts that mount it.
    pub mounted_by: Vec<String>,
    /// A password is saved (remote shares; the password itself is never shown).
    #[serde(default)]
    pub has_password: bool,
    /// A private key is saved (SFTP shares).
    #[serde(default)]
    pub has_key: bool,
    /// Connection state of a remote share; `None` for a local one.
    #[serde(default)]
    pub health: Option<ShareHealth>,
}

/// Where a remote share's connection stands (§20.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// Not used since the server started or its settings changed.
    #[default]
    Idle,
    Connected,
    Connecting,
    Failed,
    /// The SFTP host key is not confirmed yet, or it changed.
    NeedsTrust,
    /// Failed with `reconnect = manual`: waits for an admin to reconnect it.
    Disabled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareHealth {
    pub state: HealthState,
    /// What went wrong last, kept while it reconnects.
    #[serde(default)]
    pub error: Option<String>,
    /// When the share entered this state (Unix seconds).
    #[serde(default)]
    pub since_unix: Option<u64>,
    /// When it tries again by itself.
    #[serde(default)]
    pub next_try_unix: Option<u64>,
    /// Last time a connection answered (Unix seconds).
    #[serde(default)]
    pub checked_unix: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewShare {
    pub name: String,
    #[serde(flatten)]
    pub kind: ShareKind,
    #[serde(default)]
    pub quota: Option<ByteSize>,
    #[serde(default)]
    pub allow_symlink_create: bool,
    /// Passwords and keys as typed; the server seals them before writing (§16.9).
    #[serde(default)]
    pub secrets: ShareSecrets,
}

/// Passwords and keys on their way to the server. Left-out ones stay as they are.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ShareSecrets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// An OpenSSH private key, the text of the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_passphrase: Option<String>,
}

impl ShareSecrets {
    pub fn is_empty(&self) -> bool {
        self.password.is_none() && self.key.is_none() && self.key_passphrase.is_none()
    }
}

impl std::fmt::Debug for ShareSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareSecrets")
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("key", &self.key.as_ref().map(|_| "***"))
            .field(
                "key_passphrase",
                &self.key_passphrase.as_ref().map(|_| "***"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SharePatch {
    /// New location (same kind). For a remote share, passwords and keys left out are kept.
    #[serde(default)]
    pub kind: Option<ShareKind>,
    /// Option changes for a remote share (`key = value`; an empty string restores the
    /// default).
    #[serde(default)]
    pub opts: Option<toml::Table>,
    #[serde(default)]
    pub secrets: ShareSecrets,
    /// New limit; `0` removes it.
    #[serde(default)]
    pub quota: Option<ByteSize>,
    #[serde(default)]
    pub allow_symlink_create: Option<bool>,
}

/// What `share test` found, step by step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareTestReport {
    pub ok: bool,
    pub steps: Vec<ShareTestStep>,
    /// The host key an SFTP server offered (`SHA256:...`), to trust it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    /// SHA-256 of the certificate an FTPS server offered (`AB:CD:...`), when it was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareTestStep {
    pub step: String,
    pub ok: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: u64,
    pub user: String,
    pub peer: String,
    pub started_unix: u64,
    /// Bytes the client downloaded.
    pub bytes_sent: u64,
    /// Bytes the client uploaded.
    pub bytes_received: u64,
}

/// The five steps of a port change (docs/DESIGN.md §9.2), in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortStep {
    BindNew,
    FirewallBoth,
    SelfCheck,
    StopOld,
    FirewallNew,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuditQuery {
    pub from_unix: Option<u64>,
    pub to_unix: Option<u64>,
    pub user: Option<String>,
    pub action: Option<String>,
    /// 0 = server default.
    #[serde(default)]
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub time_unix: u64,
    pub action: String,
    pub user: Option<String>,
    pub peer: Option<String>,
    pub target: Option<String>,
    pub ok: bool,
    pub detail: Option<String>,
}

/// Pushed to the web console over SSE as they happen.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    SessionOpened {
        session: SessionInfo,
    },
    SessionClosed {
        id: u64,
    },
    LoginFailed {
        user: String,
        peer: String,
    },
    PortStep {
        port: u16,
        step: PortStep,
        ok: bool,
        message: Option<String>,
    },
    PortChanged {
        port: u16,
    },
    GateChanged {
        open: bool,
    },
    UsersChanged,
    SharesChanged,
    /// A remote share's connection state changed.
    ShareHealth {
        name: String,
        health: ShareHealth,
    },
    /// An agent connected, disconnected, enrolled or reported (§18.6).
    AgentHealth {
        agent: AgentInfo,
    },
    AgentRemoved {
        name: String,
    },
}

/// A new enrollment token and what to run on the agent's server (§18.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentToken {
    pub name: String,
    /// `dmn1_...`: shown once, never stored.
    pub token: String,
    pub expires_unix: u64,
    /// The command line for the target server's administrator.
    pub command: String,
}

/// What `agent update` did on one agent (§22).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUpdateResult {
    pub name: String,
    /// The version the agent came back with, if it did.
    pub version: Option<String>,
    pub ok: bool,
    pub message: String,
}

/// An agent as the console shows it (§18.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    /// Its keys are registered; before that only the token logs in.
    pub enrolled: bool,
    /// Its tunnel is up.
    pub online: bool,
    #[serde(default)]
    pub peer: Option<String>,
    /// When the current tunnel came up (Unix seconds).
    #[serde(default)]
    pub connected_unix: Option<u64>,
    /// Its last report (Unix seconds).
    #[serde(default)]
    pub last_seen_unix: Option<u64>,
    #[serde(default)]
    pub version: Option<String>,
    /// The agent allows shells (`--shell`).
    #[serde(default)]
    pub shell: bool,
    #[serde(default)]
    pub exports: Vec<crate::agents::Export>,
    /// `SHA256:...` of its inner SSH server's key, the one `ssh -J` clients see.
    #[serde(default)]
    pub host_key: Option<String>,
    /// While a token is outstanding: when it expires.
    #[serde(default)]
    pub enroll_expires_unix: Option<u64>,
}

/// A failed admin request. On the wire (control pipe and web API) it is
/// `{"code", "message", "reason"?, "params"?}`: `code` is the kind below, `message` is English
/// for the CLI and logs, and `reason`/`params` are the stable code the web console translates
/// (`crate::reason`, docs/DESIGN.md §26). Readers that know only `code` and `message` still work.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(into = "WireError", from = "WireError")]
pub enum AdminError {
    #[error("not found: {0}")]
    NotFound(Detail),
    #[error("conflict: {0}")]
    Conflict(Detail),
    #[error("invalid: {0}")]
    Invalid(Detail),
    #[error("forbidden: {0}")]
    Forbidden(Detail),
    #[error("not implemented yet: {0}")]
    NotImplemented(Detail),
    #[error("{0}")]
    Internal(Detail),
}

/// The English message of an `AdminError`, and its reason when it has one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Detail {
    pub message: String,
    pub reason: Option<Reason>,
}

impl std::fmt::Display for Detail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for Detail {
    fn from(message: String) -> Self {
        Detail {
            message,
            reason: None,
        }
    }
}

impl From<&str> for Detail {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl AdminError {
    /// The English message without the kind in front.
    pub fn message(&self) -> &str {
        &self.detail().message
    }

    pub fn reason(&self) -> Option<&Reason> {
        self.detail().reason.as_ref()
    }

    fn detail(&self) -> &Detail {
        match self {
            AdminError::NotFound(d)
            | AdminError::Conflict(d)
            | AdminError::Invalid(d)
            | AdminError::Forbidden(d)
            | AdminError::NotImplemented(d)
            | AdminError::Internal(d) => d,
        }
    }

    /// `e` as a bad request, unless a reason inside it says what kind it is.
    pub fn invalid(e: anyhow::Error) -> Self {
        match e.downcast_ref::<Reason>() {
            Some(r) => AdminError::with_message(r.clone(), format!("{e:#}")),
            None => AdminError::Invalid(e.to_string().into()),
        }
    }

    /// The error for `reason` with another English message (one with more context).
    pub fn with_message(reason: Reason, message: String) -> Self {
        let kind = reason.kind();
        let d = Detail {
            message,
            reason: Some(reason),
        };
        match kind {
            Kind::NotFound => AdminError::NotFound(d),
            Kind::Conflict => AdminError::Conflict(d),
            Kind::Invalid => AdminError::Invalid(d),
            Kind::Forbidden => AdminError::Forbidden(d),
        }
    }
}

impl From<Reason> for AdminError {
    fn from(r: Reason) -> Self {
        let message = r.to_string();
        AdminError::with_message(r, message)
    }
}

impl From<anyhow::Error> for AdminError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast_ref::<Reason>() {
            Some(r) => AdminError::with_message(r.clone(), format!("{e:#}")),
            None => AdminError::Internal(format!("{e:#}").into()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ErrorCode {
    NotFound,
    Conflict,
    Invalid,
    Forbidden,
    NotImplemented,
    Internal,
}

#[derive(Serialize, Deserialize)]
struct WireError {
    code: ErrorCode,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    params: Option<serde_json::Value>,
}

impl From<AdminError> for WireError {
    fn from(e: AdminError) -> Self {
        let (code, d) = match e {
            AdminError::NotFound(d) => (ErrorCode::NotFound, d),
            AdminError::Conflict(d) => (ErrorCode::Conflict, d),
            AdminError::Invalid(d) => (ErrorCode::Invalid, d),
            AdminError::Forbidden(d) => (ErrorCode::Forbidden, d),
            AdminError::NotImplemented(d) => (ErrorCode::NotImplemented, d),
            AdminError::Internal(d) => (ErrorCode::Internal, d),
        };
        let mut tagged = d
            .reason
            .and_then(|r| serde_json::to_value(r).ok())
            .unwrap_or_default();
        WireError {
            code,
            message: d.message,
            reason: tagged
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            params: tagged.get_mut("params").map(std::mem::take),
        }
    }
}

impl From<WireError> for AdminError {
    fn from(w: WireError) -> Self {
        // A reason this build does not know (a newer server) is dropped; the message stays.
        let reason = w.reason.and_then(|reason| {
            let mut tagged = serde_json::json!({ "reason": reason });
            if let Some(p) = w.params {
                tagged["params"] = p;
            }
            serde_json::from_value::<Reason>(tagged).ok()
        });
        let d = Detail {
            message: w.message,
            reason,
        };
        match w.code {
            ErrorCode::NotFound => AdminError::NotFound(d),
            ErrorCode::Conflict => AdminError::Conflict(d),
            ErrorCode::Invalid => AdminError::Invalid(d),
            ErrorCode::Forbidden => AdminError::Forbidden(d),
            ErrorCode::NotImplemented => AdminError::NotImplemented(d),
            ErrorCode::Internal => AdminError::Internal(d),
        }
    }
}

pub type AdminResult<T> = Result<T, AdminError>;

/// A CSV of account mounts to check or apply (docs/DESIGN.md §23). The CSV is already
/// decoded: `encoding` says how (see `mountcsv::decode`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountImport {
    pub csv: String,
    #[serde(default)]
    pub encoding: String,
    #[serde(default)]
    pub mode: crate::mountcsv::ImportMode,
    /// Only check and report what would change.
    #[serde(default)]
    pub dry_run: bool,
}

/// One line of the live log (§21).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    /// Counts up from 1 since the server started.
    pub seq: u64,
    /// Unix milliseconds.
    pub time_ms: u64,
    /// `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE`.
    pub level: String,
    pub target: String,
    pub message: String,
    /// The event's fields and those of the spans around it (`share`, `user`, ...).
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, String>,
}

/// Which live log lines to show. Empty means any.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFilter {
    /// The lowest level shown.
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub share: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    /// Text found in the message, the target or a field, ignoring case.
    #[serde(default)]
    pub text: Option<String>,
}

/// The log level now and what it goes back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLevelInfo {
    /// What was set at run time (`remote=debug`), or the starting level.
    pub spec: String,
    /// The starting level (`DAEMUN_LOG`, or `info,russh=warn`).
    pub base: String,
    /// When a level set for a while goes back to `base`.
    pub until_unix: Option<u64>,
    /// False when the server's logging cannot be changed (tests, embedded use).
    pub changeable: bool,
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn errors_carry_their_reason_over_the_wire_and_back() {
        let e = AdminError::from(Reason::UserNotFound { name: "bob".into() });
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "code": "not_found",
                "message": "no such user 'bob'",
                "reason": "user_not_found",
                "params": {"name": "bob"},
            })
        );
        assert_eq!(serde_json::from_value::<AdminError>(json).unwrap(), e);
        // A reason from a newer server is dropped, the rest stays.
        let newer = serde_json::json!({"code": "conflict", "message": "m", "reason": "brand_new"});
        let e = serde_json::from_value::<AdminError>(newer).unwrap();
        assert_eq!(e, AdminError::Conflict("m".into()));
    }

    #[test]
    fn reasons_inside_anyhow_errors_keep_their_kind() {
        let e: anyhow::Error = Reason::ShareExists { name: "pub".into() }.into();
        let e = AdminError::invalid(e.context("adding a share"));
        assert!(matches!(e, AdminError::Conflict(_)), "{e:?}");
        assert_eq!(
            e.reason(),
            Some(&Reason::ShareExists { name: "pub".into() })
        );
    }
}
