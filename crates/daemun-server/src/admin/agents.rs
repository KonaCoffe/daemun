//! Agents (docs/DESIGN.md §18.3): enrollment tokens, the list, removal.

use daemun_core::agents::{self, Token};
use std::path::Path;
use std::time::Duration;

use daemun_core::api::{AdminError, AdminResult, AgentInfo, AgentToken, AgentUpdateResult};
use daemun_core::reason::Reason;
use daemun_core::update::check;

use super::AdminService;

/// How long `daemun agent update` waits for each agent to come back with the new version.
/// The agent's own helper gives a started version 60 s to bring its tunnel up.
const UPDATE_WAIT: Duration = Duration::from_secs(90);

/// Where agents should dial: the given address, else the listen address when it is a
/// specific one, else this computer's name.
fn default_address(listen: &str) -> String {
    if !matches!(listen, "0.0.0.0" | "::" | "[::]" | "") {
        return listen.to_string();
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "localhost".into())
}

impl AdminService {
    /// The live agents, for the web console's terminal targets (§24).
    pub fn agents(&self) -> &std::sync::Arc<crate::agents::Hub> {
        &self.state.agents
    }

    pub fn list_agents(&self) -> Vec<AgentInfo> {
        self.state.agents.list()
    }

    /// Registers `name` and returns a token good for one enrollment within 24 hours.
    pub async fn add_agent(&self, name: &str, address: Option<String>) -> AdminResult<AgentToken> {
        agents::validate_name(name).map_err(|e| AdminError::Invalid(e.to_string().into()))?;
        self.token(name, address, false)
    }

    /// A new token for an enrolled agent; its keys keep working until it enrolls again.
    pub async fn rekey_agent(
        &self,
        name: &str,
        address: Option<String>,
    ) -> AdminResult<AgentToken> {
        if self.state.agents.db().get(name).is_none() {
            return Err(AdminError::from(Reason::AgentNotFound {
                name: name.to_string(),
            }));
        }
        self.token(name, address, true)
    }

    fn token(&self, name: &str, address: Option<String>, rekey: bool) -> AdminResult<AgentToken> {
        let (secret, expires_unix) = self
            .state
            .agents
            .issue_token(name, rekey)
            .map_err(|e| AdminError::Conflict(e.to_string().into()))?;
        let status = self.status();
        let host = address.unwrap_or_else(|| default_address(&status.listen_addr));
        let token = Token {
            name: name.to_string(),
            host,
            port: status.port,
            host_key: status.host_key_fingerprint,
            secret,
        }
        .encode();
        let op = if rekey { "agent-rekey" } else { "agent-add" };
        tracing::info!(target: "audit", user = "", peer = "admin", op, path = %name);
        Ok(AgentToken {
            name: name.to_string(),
            command: format!(
                "daemun-agent enroll {token} --export <name>=<folder>:<r|rw|rwdm> [--shell]"
            ),
            token,
            expires_unix,
        })
    }

    /// Forgets the agent and cuts its tunnel at once. Shares that use it stay, failing.
    pub async fn remove_agent(&self, name: &str) -> AdminResult<()> {
        self.state.agents.remove(name).map_err(|_| {
            AdminError::from(Reason::AgentNotFound {
                name: name.to_string(),
            })
        })?;
        tracing::info!(target: "audit", user = "", peer = "admin", op = "agent-del", path = %name);
        Ok(())
    }

    /// `daemun agent update`: sends `exe` to each named agent (all enrolled agents when
    /// `names` is empty) at once and reports how each came back.
    pub async fn update_agents(
        &self,
        names: Vec<String>,
        exe: &Path,
        sha256: Option<String>,
        allow_downgrade: bool,
    ) -> AdminResult<Vec<AgentUpdateResult>> {
        self.update_agents_within(names, exe, sha256, allow_downgrade, UPDATE_WAIT)
            .await
    }

    pub async fn update_agents_within(
        &self,
        names: Vec<String>,
        exe: &Path,
        sha256: Option<String>,
        allow_downgrade: bool,
        wait: Duration,
    ) -> AdminResult<Vec<AgentUpdateResult>> {
        let invalid = |e: anyhow::Error| AdminError::Invalid(format!("{e:#}").into());
        let bytes = tokio::fs::read(exe).await.map_err(|e| {
            AdminError::Invalid(format!("cannot read {}: {e}", exe.display()).into())
        })?;
        if !bytes.starts_with(b"MZ") {
            return Err(AdminError::Invalid(
                format!("{} is not a Windows program", exe.display()).into(),
            ));
        }
        let actual = agents::sha256_hex(&bytes);
        if let Some(want) = &sha256 {
            check::check_hash(&actual, want).map_err(invalid)?;
        }
        let db = self.state.agents.db();
        let names = if names.is_empty() {
            let all: Vec<String> = db
                .agents()
                .iter()
                .filter(|a| a.enrolled())
                .map(|a| a.name.clone())
                .collect();
            if all.is_empty() {
                return Err(AdminError::Invalid("no agent is enrolled".into()));
            }
            all
        } else {
            for n in &names {
                if db.get(n).is_none() {
                    return Err(AdminError::from(Reason::AgentNotFound {
                        name: n.to_string(),
                    }));
                }
            }
            names
        };
        let bytes = std::sync::Arc::new(bytes);
        let mut tasks = tokio::task::JoinSet::new();
        for (i, name) in names.iter().enumerate() {
            let hub = self.state.agents.clone();
            let (name, bytes, sha) = (name.clone(), bytes.clone(), actual.clone());
            tasks.spawn(async move {
                let r = hub.update(&name, &bytes, &sha, allow_downgrade, wait).await;
                (i, r)
            });
        }
        let mut results: Vec<Option<AgentUpdateResult>> = vec![None; names.len()];
        while let Some(done) = tasks.join_next().await {
            if let Ok((i, r)) = done {
                results[i] = Some(r);
            }
        }
        Ok(results
            .into_iter()
            .zip(names)
            .map(|(r, name)| {
                r.unwrap_or(AgentUpdateResult {
                    name,
                    version: None,
                    ok: false,
                    message: "the update task stopped".into(),
                })
            })
            .collect())
    }
}
