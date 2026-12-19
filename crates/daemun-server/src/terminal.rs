//! Web console terminal targets (docs/DESIGN.md §24). The web layer knows only
//! [`Terminals`]; each target says how a terminal on it is opened.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use daemun_core::agents::Grant;
use daemun_core::api::{AdminError, AdminResult};
use daemun_core::perm::Perm;
use daemun_core::reason::Reason;
use russh::{ChannelMsg, Disconnect};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::agents::{AgentShell, Hub};
use crate::shell::{self, Spec};
pub use crate::shell::{PtySize, TermInput, TermIo, TermOutput};

/// Where a terminal runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The Daemun server itself, as the service account (§17).
    Server,
    /// A shell on an enrolled agent, through its tunnel (§18). The agent must allow shells
    /// (`--shell`).
    Agent(String),
}

const AGENT_PREFIX: &str = "agent:";

impl Target {
    /// `server`, or `agent:<name>` (an agent may itself be called "server").
    pub fn parse(id: &str) -> Option<Self> {
        if id == "server" {
            return Some(Target::Server);
        }
        let name = id.strip_prefix(AGENT_PREFIX)?;
        daemun_core::agents::validate_name(name).ok()?;
        Some(Target::Agent(name.to_lowercase()))
    }

    /// The id used in the URL and in the audit log.
    pub fn id(&self) -> String {
        match self {
            Target::Server => "server".into(),
            Target::Agent(name) => format!("{AGENT_PREFIX}{name}"),
        }
    }
}

/// A target the console can offer.
#[derive(Debug, Clone, Serialize)]
pub struct TargetInfo {
    pub id: String,
    /// `server` or `agent`.
    pub kind: &'static str,
    /// The agent's name; absent for the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

pub type OpenFuture<'a> = Pin<Box<dyn Future<Output = AdminResult<TermIo>> + Send + 'a>>;

pub trait Terminals: Send + Sync {
    fn targets(&self) -> Vec<TargetInfo>;
    /// Starts a terminal of `size` on `target` for web admin `by`. Async because an agent
    /// target has to open a channel through its tunnel first.
    fn open<'a>(&'a self, target: &'a Target, size: PtySize, by: &'a str) -> OpenFuture<'a>;
}

/// Terminals this server can open: `cmd.exe` in the data folder, and shells on its
/// connected agents.
pub struct LocalTerminals {
    home: PathBuf,
    agents: Arc<Hub>,
}

impl LocalTerminals {
    pub fn new(home: PathBuf, agents: Arc<Hub>) -> Self {
        Self { home, agents }
    }

    async fn open_agent(&self, name: &str, size: PtySize, by: &str) -> AdminResult<TermIo> {
        let info = self
            .agents
            .list()
            .into_iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                AdminError::from(Reason::AgentNotFound {
                    name: name.to_string(),
                })
            })?;
        if !info.online {
            return Err(Reason::AgentOffline {
                name: name.to_string(),
            }
            .into());
        }
        if !info.shell {
            return Err(Reason::AgentNoShell {
                name: name.to_string(),
            }
            .into());
        }
        // The agent audits the shell under the web admin's name; admin names follow the
        // same rules as account names, so it accepts it as an identity.
        let grant = Grant {
            perm: Perm::default(),
            shell: true,
            service: false,
        };
        let shell = self
            .agents
            .open_shell(name, by, grant, size.cols, size.rows)
            .await
            .map_err(|e| {
                AdminError::Internal(format!("cannot open a shell on '{name}': {e:#}").into())
            })?;
        Ok(relay_agent(shell))
    }
}

impl Terminals for LocalTerminals {
    fn targets(&self) -> Vec<TargetInfo> {
        let mut out = vec![TargetInfo {
            id: Target::Server.id(),
            kind: "server",
            name: None,
        }];
        let mut agents: Vec<_> = self
            .agents
            .list()
            .into_iter()
            .filter(|a| a.online && a.shell)
            .collect();
        agents.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(agents.into_iter().map(|a| TargetInfo {
            id: Target::Agent(a.name.to_lowercase()).id(),
            kind: "agent",
            name: Some(a.name),
        }));
        out
    }

    fn open<'a>(&'a self, target: &'a Target, size: PtySize, by: &'a str) -> OpenFuture<'a> {
        Box::pin(async move {
            match target {
                Target::Server => shell::spawn_terminal(Spec {
                    command: None,
                    pty: Some(size),
                    home: self.home.clone(),
                    // Tells `daemun service restart|update` it runs inside a session, and
                    // whom to name in the audit log.
                    user: format!("web:{by}"),
                })
                .map_err(|e| AdminError::Internal(format!("cannot start the shell: {e}").into())),
                Target::Agent(name) => self.open_agent(name, size, by).await,
            }
        })
    }
}

/// Relays an agent's shell channel to [`TermIo`]. Dropping the input sender closes the
/// channel, which ends the shell on the agent.
fn relay_agent(shell: AgentShell) -> TermIo {
    let (out_tx, out_rx) = mpsc::channel::<TermOutput>(64);
    let (in_tx, mut in_rx) = mpsc::channel::<TermInput>(256);
    tokio::spawn(async move {
        let AgentShell { ssh, mut channel } = shell;
        let mut code = None;
        loop {
            tokio::select! {
                msg = channel.wait() => match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        // Waits while the browser is slow, like a local terminal.
                        if out_tx.send(TermOutput::Data(data.to_vec())).await.is_err() {
                            break;
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => code = Some(exit_status),
                    Some(ChannelMsg::Close) | None => break,
                    Some(_) => {}
                },
                input = in_rx.recv() => match input {
                    Some(TermInput::Data(d)) => {
                        if channel.data(&d[..]).await.is_err() {
                            break;
                        }
                    }
                    Some(TermInput::Resize(s)) => {
                        let _ = channel.window_change(s.cols, s.rows, 0, 0).await;
                    }
                    // The browser went away: end the shell.
                    None => {
                        let _ = channel.close().await;
                        code = None;
                        break;
                    }
                },
            }
        }
        let _ = out_tx.send(TermOutput::Exit(code)).await;
        drop(channel);
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            ssh.disconnect(Disconnect::ByApplication, "terminal closed", ""),
        )
        .await;
    });
    TermIo {
        input: in_tx,
        output: out_rx,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_parse_by_id() {
        assert_eq!(Target::parse("server"), Some(Target::Server));
        assert_eq!(Target::Server.id(), "server");
        assert_eq!(
            Target::parse("agent:SRV01"),
            Some(Target::Agent("srv01".into()))
        );
        assert_eq!(Target::parse("agent:server").unwrap().id(), "agent:server");
        assert_eq!(Target::parse("srv01"), None);
        assert_eq!(Target::parse("agent:"), None);
        assert_eq!(Target::parse("agent:a/b"), None);
        assert_eq!(Target::parse(""), None);
    }

    #[tokio::test]
    async fn unknown_agent_is_not_found() {
        let t = LocalTerminals::new(std::env::temp_dir(), Arc::new(Hub::new(None)));
        assert_eq!(t.targets().len(), 1);
        let size = PtySize { cols: 80, rows: 24 };
        assert!(matches!(
            t.open(&Target::Agent("srv01".into()), size, "root").await,
            Err(AdminError::NotFound(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn local_terminal_runs_a_unix_shell() {
        use crate::shell::{TermInput, TermOutput};
        let t = LocalTerminals::new(std::env::temp_dir(), Arc::new(Hub::new(None)));
        let size = PtySize { cols: 80, rows: 24 };
        let mut io = t.open(&Target::Server, size, "root").await.unwrap();
        io.input
            .send(TermInput::Data(b"echo daemun-$((40+2)); exit 7\n".to_vec()))
            .await
            .unwrap();
        let mut seen = String::new();
        let code = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match io.output.recv().await {
                    Some(TermOutput::Data(d)) => seen.push_str(&String::from_utf8_lossy(&d)),
                    Some(TermOutput::Exit(c)) => return c,
                    None => return None,
                }
            }
        })
        .await
        .expect("the shell exits");
        assert!(seen.contains("daemun-42"), "{seen}");
        assert_eq!(code, Some(7));
    }
}
