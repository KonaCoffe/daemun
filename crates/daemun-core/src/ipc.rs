//! Control pipe protocol (docs/DESIGN.md §11): one JSON object per line each way.

use serde::{Deserialize, Serialize};

use crate::api::{
    AdminError, AuditEntry, AuditQuery, NewShare, NewUser, SessionInfo, ShareInfo, SharePatch,
    ShareTestReport, Status, UserInfo, UserPatch,
};
use crate::users::Mount;

pub const PIPE_NAME: &str = r"\\.\pipe\daemun-ctl";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    UserList,
    UserAdd {
        user: NewUser,
    },
    UserUpdate {
        name: String,
        patch: UserPatch,
    },
    UserDel {
        name: String,
    },
    SessionList,
    SessionKick {
        id: u64,
    },
    /// Runs all five steps of §9.2 in the server; `firewall: false` skips the rule.
    SetPort {
        port: u16,
        firewall: bool,
    },
    FirewallSync,
    SetGate {
        open: bool,
    },
    ConfigReload,
    Audit {
        query: AuditQuery,
    },
    ShareList,
    ShareAdd {
        share: NewShare,
    },
    ShareUpdate {
        name: String,
        patch: SharePatch,
    },
    ShareDel {
        name: String,
        force: bool,
    },
    ShareTest {
        name: String,
    },
    /// Trusts an SFTP share's host key (`SHA256:...`).
    ShareTrust {
        name: String,
        host_key: String,
    },
    /// Drops a remote share's connections and tries at once.
    ShareReconnect {
        name: String,
    },
    /// Replaces all of a user's mounts.
    UserMounts {
        name: String,
        mounts: Vec<Mount>,
    },
    QuotaRescan,
    /// Checks or applies a CSV of account mounts.
    MountImport {
        import: crate::api::MountImport,
    },
    /// Live log lines after `after` (a line's `seq`) that pass `filter`.
    LogSince {
        after: u64,
        #[serde(default)]
        filter: crate::api::LogFilter,
        limit: usize,
    },
    /// Shows the log level, or sets it (`spec`, "default" to go back) for `minutes`.
    LogLevel {
        #[serde(default)]
        spec: Option<String>,
        #[serde(default)]
        minutes: Option<u64>,
    },
    /// Account mounts as CSV, of every account or one.
    MountExport {
        user: Option<String>,
    },
    /// `daemun service update` is about to hand over to its helper: audit `update-start`.
    UpdateBegin {
        kind: crate::update::Kind,
        from: String,
        to: String,
        sha256: String,
        /// The SSH account that ran the command, if it came from a session.
        #[serde(default)]
        user: Option<String>,
    },
    /// The update helper finished: audit the outcome in `update\state.json` if not yet.
    UpdateReport,
    AgentList,
    /// Registers an agent and returns its enrollment token. `address` is Daemun's address
    /// as the agent will dial it (default: this computer's name).
    AgentAdd {
        name: String,
        #[serde(default)]
        address: Option<String>,
    },
    /// A new token for an agent (server replaced or keys lost).
    AgentRekey {
        name: String,
        #[serde(default)]
        address: Option<String>,
    },
    /// Forgets the agent and cuts its tunnel.
    AgentDel {
        name: String,
    },
    /// Sends a new daemun-agent.exe (a path on this server) to agents and waits for each to
    /// come back with it.
    AgentUpdate {
        /// Agent names; empty means every enrolled agent.
        names: Vec<String>,
        exe: std::path::PathBuf,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        allow_downgrade: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", content = "data", rename_all = "snake_case")]
pub enum Response {
    Ok,
    Status(Status),
    Users(Vec<UserInfo>),
    Sessions(Vec<SessionInfo>),
    Audit(Vec<AuditEntry>),
    Shares(Vec<ShareInfo>),
    ShareTest(ShareTestReport),
    MountImport(crate::mountcsv::ImportReport),
    Text(String),
    Health(crate::api::ShareHealth),
    Logs {
        lines: Vec<crate::api::LogLine>,
        /// The newest line number, to ask from next time.
        last: u64,
    },
    LogLevel(crate::api::LogLevelInfo),
    Agents(Vec<crate::api::AgentInfo>),
    AgentToken(crate::api::AgentToken),
    AgentUpdate(Vec<crate::api::AgentUpdateResult>),
    Error(AdminError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format_is_tagged_json() {
        let line = serde_json::to_string(&Request::SetPort {
            port: 2022,
            firewall: true,
        })
        .unwrap();
        assert_eq!(line, r#"{"op":"set_port","port":2022,"firewall":true}"#);
        let err =
            serde_json::to_string(&Response::Error(AdminError::NotFound("bob".into()))).unwrap();
        assert_eq!(
            err,
            r#"{"result":"error","data":{"code":"not_found","message":"bob"}}"#
        );
    }
}
