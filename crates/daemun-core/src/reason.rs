//! Why an admin request failed, as a stable code with its values (docs/DESIGN.md §26).
//!
//! `AdminError` carries one of these next to its English message. The CLI prints the message;
//! the web console looks the code up in its language pack (`errors.reason.<code>` in
//! `web/src/i18n/locales/*.json`) and fills `{name}`-style placeholders from the values.
//! Codes and value names are part of the API: add new ones freely, never rename or reuse one,
//! and add each new code to every language pack (`npm run check` fails otherwise).
//!
//! Core functions that return `anyhow::Result` raise these with `Err(Reason::X.into())`;
//! `AdminError::from(anyhow::Error)` finds them again with `downcast_ref`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "reason", content = "params", rename_all = "snake_case")]
pub enum Reason {
    // ---- not found ----
    #[error("no such API endpoint")]
    ApiNotFound,
    #[error("no such user '{name}'")]
    UserNotFound { name: String },
    #[error("no such share '{name}'")]
    ShareNotFound { name: String },
    #[error("no such agent '{name}'")]
    AgentNotFound { name: String },
    #[error("no such session {id}")]
    SessionNotFound { id: String },
    #[error("no such administrator '{name}'")]
    AdminNotFound { name: String },
    #[error("no terminal target '{target}'")]
    TerminalTargetNotFound { target: String },

    // ---- conflict ----
    #[error("user '{name}' already exists")]
    UserExists { name: String },
    #[error("administrator '{name}' already exists")]
    AdminExists { name: String },
    #[error("there is an administrator already: log in, or add another with `daemun admin add`")]
    AdminsExist,
    #[error("share '{name}' already exists")]
    ShareExists { name: String },
    #[error("share '{name}' is mounted by {users}: remove those mounts first, or force")]
    ShareMounted { name: String, users: String },
    #[error("accounts or shared folders changed during the import; check the file again")]
    ImportStale,
    #[error("the server is not listening")]
    NotListening,
    #[error("port {port} is in use by another program")]
    PortInUse { port: u16 },
    #[error("port {port} cannot be used: reserved by the system or held by another program")]
    PortReserved { port: u16 },
    #[error("agent '{name}' is not connected")]
    AgentOffline { name: String },

    // ---- invalid ----
    #[error("bad request: {detail}")]
    BadRequest { detail: String },
    #[error("port must be 1-65535")]
    PortOutOfRange,
    #[error("'{id}' is not a session id")]
    InvalidSessionId { id: String },
    #[error("user name must be 1-32 chars of a-z, 0-9, '_', '-', '.'")]
    InvalidUserName,
    #[error("share name must be 1-32 chars of a-z, 0-9, '_', '-', '.'")]
    InvalidShareName,
    #[error("password must be at least {min} characters")]
    PasswordTooShort { min: usize },
    #[error(
        "password is too simple: mix at least two of upper case, lower case, digits and other \
         characters, without repeating a few"
    )]
    PasswordTooSimple,
    #[error("password must not contain the name")]
    PasswordHasName,
    #[error("not a usable public key: {detail}")]
    InvalidSshKey { detail: String },
    #[error("the key {fingerprint} is listed twice")]
    DuplicateSshKey { fingerprint: String },
    #[error("an account that logs in with keys only needs at least one key")]
    KeyOnlyNeedsKey,
    #[error(
        "'{value}' is not an address the firewall takes: give `any`, or addresses, prefixes \
         (10.0.0.0/8) and ranges (10.0.0.1-10.0.0.9), comma-separated"
    )]
    FirewallRemote { value: String },
    #[error("that rule would shut out {peer}, the address you are connected from")]
    FirewallShutsYouOut { peer: String },
    #[error("home directory {path} does not exist")]
    FolderMissing { path: String },
    #[error(
        "folder {path} does not exist (the service reaches network shares as this computer's \
         account, DOMAIN\\HOST$)"
    )]
    NetworkFolderMissing { path: String },
    #[error("invalid mount path '{path}'")]
    InvalidMountPath { path: String },
    #[error("a mount cannot replace '/': that is the home folder")]
    MountAtRoot,
    #[error("invalid sub-path '{sub}'")]
    InvalidSubPath { sub: String },
    #[error("two mounts at '{path}'")]
    DuplicateMount { path: String },
    #[error("share '{share}' does not exist")]
    MountShareMissing { share: String },
    #[error("a share cannot change its kind; add a new share instead")]
    ShareKindFixed,
    #[error("that is this Daemun server's own host key; a share cannot relay to itself")]
    ShareSelfRelay,
    #[error("'{name}' is a local folder; only remote shares connect")]
    ShareNotRemote { name: String },
    #[error("keep at least 1 day")]
    KeepAtLeastOneDay,
    #[error("log_file_max_mb must not be larger than log_max_mb")]
    LogFileOverTotal,
    #[error("'{listen}' is not an IP:port address for the web console")]
    WebAddress { listen: String },
    #[error("this computer has no address {listen} for the web console")]
    WebAddressMissing { listen: String },
    #[error(
        "refusing to serve the web console on {listen} without TLS: set [web].tls_cert and \
         tls_key, listen on 127.0.0.1, or accept plain HTTP with [web].allow_http = true"
    )]
    WebNeedsTls { listen: String },
    #[error("[web] needs both tls_cert and tls_key, or neither")]
    WebTlsPair,
    #[error("the web console's certificate or key cannot be used: {detail}")]
    WebTlsFiles { detail: String },
    #[error("port {port} is the SFTP port; give the web console another one")]
    WebPortIsSftp { port: u16 },

    // ---- forbidden ----
    // `needs_terminal_right` was this until 0.1.1; the code is not free for another use.
    #[error(
        "{what} needs the server administrator right: it reaches as far as the service account"
    )]
    NeedsServerRight { what: Privilege },
    #[error("wrong password")]
    WrongPassword,
    #[error("the setup code is wrong or has expired; get a new one with `daemun admin setup-code`")]
    SetupCodeWrong,
    #[error("administrators cannot remove themselves or their own rights here")]
    OwnRights,
    #[error("the web terminal is off (daemun web terminal on)")]
    WebTerminalOff,
    #[error("missing or wrong X-Daemun-CSRF header")]
    CsrfMismatch,
    #[error("this admin may not open the terminal (daemun admin set <name> --terminal true)")]
    TerminalNotAllowed,
    #[error("terminal requests must come from the console itself")]
    TerminalCrossOrigin,
    #[error(
        "an SFTP account is also named '{admin}'; open agent shells as an administrator whose \
         name no account uses"
    )]
    AdminNameIsAccount { admin: String },
    #[error("agent '{name}' does not allow shells (enroll it with --shell)")]
    AgentNoShell { name: String },
}

/// What needs the server administrator right in `Reason::NeedsServerRight` (§12.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Privilege {
    HomeFolder,
    Shell,
    Agents,
    WideAccount,
    ShareFolder,
    AuditPrune,
    Retention,
    WebAccess,
    WebTerminal,
    Administrators,
    Firewall,
    AgentUpdate,
}

impl std::fmt::Display for Privilege {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Privilege::HomeFolder => "choosing an account's home folder",
            Privilege::Shell => "giving an account a shell",
            Privilege::Agents => "letting an account reach agents",
            Privilege::WideAccount => {
                "setting the password of, or turning on, an account with a shell or agents"
            }
            Privilege::ShareFolder => "sharing a folder of this server",
            Privilege::AuditPrune => "cleaning up the audit log",
            Privilege::Retention => "changing how long logs are kept",
            Privilege::WebAccess => "changing how the web console is reached",
            Privilege::WebTerminal => "turning the web terminal on or off",
            Privilege::Administrators => "managing administrators",
            Privilege::Firewall => "changing who may connect",
            Privilege::AgentUpdate => "updating agents",
        })
    }
}

/// The `AdminError` kind (and HTTP status) a reason belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    NotFound,
    Conflict,
    Invalid,
    Forbidden,
}

impl Reason {
    pub fn kind(&self) -> Kind {
        use Reason::*;
        match self {
            ApiNotFound
            | UserNotFound { .. }
            | ShareNotFound { .. }
            | AgentNotFound { .. }
            | SessionNotFound { .. }
            | AdminNotFound { .. }
            | TerminalTargetNotFound { .. } => Kind::NotFound,
            UserExists { .. }
            | ShareExists { .. }
            | AdminExists { .. }
            | AdminsExist
            | ShareMounted { .. }
            | ImportStale
            | NotListening
            | PortInUse { .. }
            | PortReserved { .. }
            | AgentOffline { .. } => Kind::Conflict,
            BadRequest { .. }
            | PortOutOfRange
            | InvalidSessionId { .. }
            | InvalidUserName
            | InvalidShareName
            | PasswordTooShort { .. }
            | PasswordTooSimple
            | PasswordHasName
            | InvalidSshKey { .. }
            | DuplicateSshKey { .. }
            | KeyOnlyNeedsKey
            | FirewallRemote { .. }
            | FirewallShutsYouOut { .. }
            | FolderMissing { .. }
            | NetworkFolderMissing { .. }
            | InvalidMountPath { .. }
            | MountAtRoot
            | InvalidSubPath { .. }
            | DuplicateMount { .. }
            | MountShareMissing { .. }
            | ShareKindFixed
            | ShareSelfRelay
            | ShareNotRemote { .. }
            | KeepAtLeastOneDay
            | LogFileOverTotal
            | WebAddress { .. }
            | WebAddressMissing { .. }
            | WebNeedsTls { .. }
            | WebTlsPair
            | WebTlsFiles { .. }
            | WebPortIsSftp { .. } => Kind::Invalid,
            NeedsServerRight { .. }
            | WrongPassword
            | SetupCodeWrong
            | OwnRights
            | WebTerminalOff
            | CsrfMismatch
            | TerminalNotAllowed
            | TerminalCrossOrigin
            | AdminNameIsAccount { .. }
            | AgentNoShell { .. } => Kind::Forbidden,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_serialize_as_code_and_params() {
        let v = serde_json::to_value(Reason::UserNotFound { name: "bob".into() }).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"reason": "user_not_found", "params": {"name": "bob"}})
        );
        let v = serde_json::to_value(Reason::ImportStale).unwrap();
        assert_eq!(v, serde_json::json!({"reason": "import_stale"}));
        let v = serde_json::to_value(Reason::NeedsServerRight {
            what: Privilege::Shell,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"reason": "needs_server_right", "params": {"what": "shell"}})
        );
    }
}
